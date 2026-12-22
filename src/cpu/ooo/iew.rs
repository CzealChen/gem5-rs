use super::*;

enum IssueOutcome {
    Issued,
    WalkStarted,
    Blocked,
}

impl OutOfOrderCore {
    pub(crate) fn iew_dispatch_step(&mut self, at: u64) {
        let mut dispatched = 0;
        while dispatched < self.config.dispatch_width.get() {
            let Some(entry) = self.dispatch_queue.pop_ready(at) else {
                break;
            };
            match entry {
                DispatchEntry::Iq(entry) => self.iq.push(entry),
                DispatchEntry::Memory(memory) => {
                    let is_store = memory.kind == MemoryKind::Store;
                    let dependency = match memory.kind {
                        MemoryKind::Load | MemoryKind::Store => {
                            let dependency =
                                self.store_set.dispatch(memory.pc, memory.seq, is_store);
                            let dependency =
                                dependency.filter(|&dependency| self.lsq.pending_store(dependency));
                            if dependency.is_some() {
                                self.metrics.store_set_predictions += 1;
                            }
                            dependency
                        }
                        MemoryKind::Atomic => None,
                    };
                    match memory.kind {
                        MemoryKind::Load => self.lsq.allocate_load(
                            memory.seq,
                            memory.pc,
                            memory.word,
                            memory.sources,
                            dependency,
                        ),
                        MemoryKind::Store => self.lsq.allocate_store(
                            memory.seq,
                            memory.pc,
                            memory.word,
                            memory.sources,
                            dependency,
                        ),
                        MemoryKind::Atomic => self.lsq.allocate_atomic(
                            memory.seq,
                            memory.pc,
                            memory.word,
                            memory.sources,
                        ),
                    }
                }
            }
            self.metrics.iew_dispatched += 1;
            dispatched += 1;
        }
    }

    fn issue_iq_entry(&mut self, at: u64, seq: u64) -> Result<IssueOutcome, Fault> {
        let Some(entry) = self.iq.get(seq).cloned() else {
            return Ok(IssueOutcome::Blocked);
        };
        let fu_kind = match entry.class {
            Class::Multiply => FuKind::Multiply,
            Class::Divide => FuKind::Divide,
            _ => FuKind::Alu,
        };
        if !self.acquire_fu(fu_kind, at) {
            self.metrics.fu_wait_events += 1;
            return Ok(IssueOutcome::Blocked);
        }
        let entry = self.iq.take(seq).expect("iq candidate");
        let operands = entry
            .sources
            .map(|source| source.map_or(0, |phys| self.phys_values[phys]));
        self.release_sources(entry.sources);
        self.execute_entry(at, entry, operands)?;
        Ok(IssueOutcome::Issued)
    }

    fn fault_memory_entry(&mut self, at: u64, seq: u64, pc: u64, word: u32, fault: riscv::Fault) {
        self.lsq.mark_issued(seq);
        let sources = self.lsq.take_sources(seq);
        self.release_sources(sources);
        self.complete_register(
            at,
            seq,
            &riscv::Commit {
                pc,
                instruction: word,
                next_pc: pc,
                register_write: None,
            },
            Some(isa_fault(fault, None)),
        );
        self.lsq.resolve_load(seq);
    }

    fn issue_memory_entry(
        &mut self,
        at: u64,
        seq: u64,
        actions: &mut Vec<SourceAction>,
    ) -> Result<IssueOutcome, Fault> {
        let Some(entry) = self.lsq.issue(seq) else {
            return Ok(IssueOutcome::Blocked);
        };
        let kind = entry.kind;
        let head = self.rob_order.front().copied() == Some(seq);
        if self.lsq.dependency_blocked(seq) {
            self.metrics.store_set_wait_events += 1;
            return Ok(IssueOutcome::Blocked);
        }
        if kind == MemoryKind::Load {
            let older_blocked = self.lsq.older_unresolved_load(seq)
                || self.lsq.older_ordered_store(seq)
                || self.rob_order.iter().any(|&older| {
                    older < seq
                        && self
                            .rob
                            .get(&older)
                            .is_some_and(|entry| entry.atomic_memory)
                })
                || (self.arch.machine.is_some() && self.lsq.older_unresolved_store(seq));
            if older_blocked {
                self.metrics.memory_order_wait_events += 1;
                return Ok(IssueOutcome::Blocked);
            }
        } else if !head && (kind == MemoryKind::Atomic || self.arch.machine.is_some()) {
            return Ok(IssueOutcome::Blocked);
        }
        let instruction = Decoded::new(entry.word);
        let memory_fu = match kind {
            MemoryKind::Load => FuKind::MemoryLoad,
            MemoryKind::Store => FuKind::MemoryStore,
            MemoryKind::Atomic => FuKind::MemoryAtomic,
        };
        let operands = entry
            .sources
            .map(|source| source.map_or(0, |phys| self.phys_values[phys]));
        let pending = match instruction.execute(entry.pc, operands) {
            Ok(Step::Memory(pending)) => pending,
            Ok(Step::Commit(commit)) => {
                self.lsq.mark_issued(seq);
                let sources = self.lsq.take_sources(seq);
                self.release_sources(sources);
                self.complete_register(at, seq, &commit, None);
                self.lsq.resolve_load(seq);
                return Ok(IssueOutcome::Issued);
            }
            Err(fault) => {
                self.fault_memory_entry(at, seq, entry.pc, entry.word, fault);
                return Ok(IssueOutcome::Issued);
            }
        };
        let physical = match entry.translation {
            Some(Ok(physical)) => physical,
            Some(Err(fault)) => {
                self.fault_memory_entry(at, seq, entry.pc, entry.word, fault);
                return Ok(IssueOutcome::Issued);
            }
            None => match self.arch.data_translation(&pending, at) {
                Translation::Physical(physical) => {
                    self.lsq.set_translation(seq, Some(Ok(physical)));
                    physical
                }
                Translation::Fault(fault) => {
                    self.fault_memory_entry(at, seq, entry.pc, entry.word, fault);
                    return Ok(IssueOutcome::Issued);
                }
                Translation::Walk(walk, address, operation) => {
                    let id = self.requests.allocate();
                    actions.push(SourceAction::Send {
                        at,
                        id,
                        address,
                        operation,
                    });
                    self.lsq.start_walk(id, seq, walk);
                    return Ok(IssueOutcome::WalkStarted);
                }
                Translation::Busy | Translation::Stale => {
                    return Ok(IssueOutcome::Blocked);
                }
            },
        };
        let (_, size, _) = pending.location();
        if kind == MemoryKind::Load {
            if self.access_policy(physical, size).read != ReadPolicy::Forward && !head {
                return Ok(IssueOutcome::Blocked);
            }
            let resolution = self
                .lsq
                .older_store_load(seq, physical.0, size, &self.stores);
            match resolution {
                stores::Load::Wait => {
                    self.metrics.store_buffer_wait_events += 1;
                    return Ok(IssueOutcome::Blocked);
                }
                stores::Load::Forward { data, .. } => {
                    if !self.acquire_fu(memory_fu, at) {
                        self.metrics.fu_wait_events += 1;
                        return Ok(IssueOutcome::Blocked);
                    }
                    self.metrics.load_forwarded += 1;
                    let response = ResponseResult::ReadData(data.into());
                    let effect = self.arch.memory_effect(&pending, physical, &response);
                    let commit = pending
                        .complete(riscv::Response::from_memory(&response).0)
                        .expect("forwarded load completes");
                    self.lsq.mark_issued(seq);
                    let sources = self.lsq.take_sources(seq);
                    self.release_sources(sources);
                    self.lsq.set_load_access(seq, physical, size);
                    self.schedule_writeback(
                        at,
                        seq,
                        PendingWriteback {
                            commit,
                            fault: None,
                            effect,
                            exit_code: None,
                        },
                        0,
                    );
                    return Ok(IssueOutcome::Issued);
                }
                stores::Load::Read => {
                    if !self.acquire_fu(memory_fu, at) {
                        self.metrics.fu_wait_events += 1;
                        return Ok(IssueOutcome::Blocked);
                    }
                    self.metrics.loads_sent += 1;
                    self.lsq.set_load_access(seq, physical, size);
                    self.lsq.resolve_load(seq);
                    self.lsq.mark_issued(seq);
                    let sources = self.lsq.take_sources(seq);
                    self.release_sources(sources);
                    self.send_memory(at, seq, pending, physical, actions);
                    return Ok(IssueOutcome::Issued);
                }
            }
        }
        if kind == MemoryKind::Store {
            if self.access_policy(physical, size).write == WritePolicy::Buffered
                && let Access::Write { data, .. } = pending.access()
            {
                if !self.acquire_fu(memory_fu, at) {
                    self.metrics.fu_wait_events += 1;
                    return Ok(IssueOutcome::Blocked);
                }
                let data = data.clone();
                let response = ResponseResult::WriteAck;
                let effect = self.arch.memory_effect(&pending, physical, &response);
                let commit = pending
                    .complete(riscv::Response::WriteAck)
                    .expect("buffered store completes");
                self.lsq.mark_issued(seq);
                let sources = self.lsq.take_sources(seq);
                self.release_sources(sources);
                self.complete_register(at, seq, &commit, None);
                if let Some(rob) = self.rob.get_mut(&seq) {
                    rob.effect = effect;
                }
                self.lsq.set_store_data(seq, physical, data);
                self.store_set.issued_store(entry.pc, seq);
                self.memory_order_violation(seq, entry.pc, physical.0, size, at);
                return Ok(IssueOutcome::Issued);
            }
            self.lsq.mark_store_ordered(seq);
            self.store_set.issued_store(entry.pc, seq);
            self.memory_order_violation(seq, entry.pc, physical.0, size, at);
            if !head {
                return Ok(IssueOutcome::Blocked);
            }
            if !self.acquire_fu(memory_fu, at) {
                self.metrics.fu_wait_events += 1;
                return Ok(IssueOutcome::Blocked);
            }
            self.lsq.mark_issued(seq);
            let sources = self.lsq.take_sources(seq);
            self.release_sources(sources);
            self.send_memory(at, seq, pending, physical, actions);
            return Ok(IssueOutcome::Issued);
        }
        self.memory_order_violation(seq, entry.pc, physical.0, size, at);
        if !head {
            return Ok(IssueOutcome::Blocked);
        }
        if !self.acquire_fu(memory_fu, at) {
            self.metrics.fu_wait_events += 1;
            return Ok(IssueOutcome::Blocked);
        }
        self.lsq.mark_issued(seq);
        let sources = self.lsq.take_sources(seq);
        self.release_sources(sources);
        self.send_memory(at, seq, pending, physical, actions);
        Ok(IssueOutcome::Issued)
    }

    pub(crate) fn issue_step(
        &mut self,
        at: u64,
        actions: &mut Vec<SourceAction>,
    ) -> Result<(), Fault> {
        let mut issued = 0;
        let mut cursor = None;
        self.memory_units_used = 0;
        self.load_ports_used = 0;
        self.store_ports_used = 0;
        while issued < self.config.issue_width.get() {
            let iq_seq = self.iq.next_ready_after(cursor, &self.phys_ready);
            let lsq_seq = self.lsq.next_ready_after(cursor, &self.phys_ready);
            let seq = match (iq_seq, lsq_seq) {
                (Some(iq), Some(memory)) => iq.min(memory),
                (Some(iq), None) => iq,
                (None, Some(memory)) => memory,
                (None, None) => break,
            };
            let outcome = if iq_seq == Some(seq) {
                self.issue_iq_entry(at, seq)?
            } else {
                self.issue_memory_entry(at, seq, actions)?
            };
            match outcome {
                IssueOutcome::Issued => {
                    issued += 1;
                    cursor = None;
                }
                IssueOutcome::WalkStarted => {
                    issued += 1;
                    cursor = Some(seq);
                }
                IssueOutcome::Blocked => cursor = Some(seq),
            }
        }
        self.metrics.issued += issued as u64;
        self.metrics.alu_unit_cycles +=
            self.alu_busy.iter().filter(|&&until| until > at).count() as u64;
        self.metrics.multiply_divide_unit_cycles += self
            .multiply_divide_busy
            .iter()
            .filter(|&&until| until > at)
            .count() as u64;
        self.metrics.memory_unit_cycles += self.memory_units_used as u64;
        if issued == 0 {
            if self.iq.is_empty() && !self.lsq.has_pending_issue() {
                self.metrics.issue_idle_cycles += 1;
            } else {
                self.metrics.issue_stalled_cycles += 1;
            }
        }
        Ok(())
    }
}
