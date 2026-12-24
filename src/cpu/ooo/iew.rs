use super::*;

pub(super) struct Execution {
    due: u64,
    pub(super) seq: u64,
    operation: ExecutionOp,
}

enum ExecutionOp {
    Compute(IqEntry, [u64; 2]),
    Memory,
}

enum IssueOutcome {
    Issued,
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

    fn issue_iq_entry(&mut self, at: u64, candidate: iq::Candidate) -> Result<IssueOutcome, Fault> {
        let fu_kind = match candidate.class {
            IqClass::Multiply => FuKind::Multiply,
            IqClass::Divide => FuKind::Divide,
            IqClass::Alu => FuKind::Alu,
        };
        if !self.acquire_fu(fu_kind, at) {
            self.metrics.fu_wait_events += 1;
            return Ok(IssueOutcome::Blocked);
        }
        let entry = self.iq.take(candidate);
        let operands = entry
            .sources
            .map(|source| source.map_or(0, |phys| self.phys_values[phys]));
        self.release_sources(entry.sources);
        if self.config.issue_to_execute_delay == 0 {
            self.execute_entry(at, entry, operands)?;
        } else {
            self.executing.push_back(Execution {
                due: self.after(at, self.config.issue_to_execute_delay),
                seq: entry.seq,
                operation: ExecutionOp::Compute(entry, operands),
            });
        }
        Ok(IssueOutcome::Issued)
    }

    fn fault_memory_entry(&mut self, at: u64, seq: u64, pc: u64, word: u32, fault: riscv::Fault) {
        self.lsq.complete_issue(seq);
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
        let head = self.rob_head(at) == Some(seq);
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
        if self.config.issue_to_execute_delay > 0 {
            if self.memory_units_used >= self.config.memory_units.get() {
                self.metrics.fu_wait_events += 1;
                return Ok(IssueOutcome::Blocked);
            }
            self.memory_units_used += 1;
            self.lsq.schedule(seq);
            self.executing.push_back(Execution {
                due: self.after(at, self.config.issue_to_execute_delay),
                seq,
                operation: ExecutionOp::Memory,
            });
            return Ok(IssueOutcome::Issued);
        }
        self.execute_memory(at, seq, entry, actions)
    }

    fn execute_memory(
        &mut self,
        at: u64,
        seq: u64,
        entry: lsq::MemoryIssue,
        actions: &mut Vec<SourceAction>,
    ) -> Result<IssueOutcome, Fault> {
        let kind = entry.kind;
        let head = self.rob_head(at) == Some(seq);
        if kind == MemoryKind::Load && self.lsq.older_ordered_store(seq) {
            self.metrics.memory_order_wait_events += 1;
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
                self.lsq.complete_issue(seq);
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
        if !self.request_slot_available() {
            return Ok(IssueOutcome::Blocked);
        }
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
                    return Ok(IssueOutcome::Issued);
                }
                Translation::Busy | Translation::Stale => {
                    return Ok(IssueOutcome::Blocked);
                }
            },
        };
        let (_, size, _) = pending.location();
        let policy = self.access_policy(physical, size);
        let ordered = match kind {
            MemoryKind::Load => policy.read == ReadPolicy::Response,
            MemoryKind::Store => policy.write == WritePolicy::Response,
            MemoryKind::Atomic => true,
        };
        if ordered {
            if kind == MemoryKind::Store {
                self.lsq.mark_store_ordered(seq);
            }
            if !head || self.stores.len() != 0 {
                self.metrics.memory_order_wait_events += 1;
                return Ok(IssueOutcome::Blocked);
            }
        }
        if kind == MemoryKind::Load {
            if self.lsq.older_partial_load(seq, physical, size) {
                self.metrics.memory_order_wait_events += 1;
                return Ok(IssueOutcome::Blocked);
            }
            let resolution = self
                .lsq
                .older_store_load(seq, physical.0, size, &self.stores);
            match resolution {
                stores::Load::Wait => {
                    self.lsq.wait_for_partial_store(seq, physical, size);
                    self.metrics.store_buffer_wait_events += 1;
                    return Ok(IssueOutcome::Blocked);
                }
                stores::Load::Forward { data, .. } => {
                    if !self.acquire_fu(FuKind::MemoryLocal, at) {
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
                    self.lsq.mark_issued(seq);
                    let sources = self.lsq.take_sources(seq);
                    self.release_sources(sources);
                    self.send_memory(at, seq, pending, physical, actions);
                    return Ok(IssueOutcome::Issued);
                }
            }
        }
        if kind == MemoryKind::Store {
            if policy.write == WritePolicy::Buffered
                && let Access::Write { data, .. } = pending.access()
            {
                if !self.acquire_fu(FuKind::MemoryLocal, at) {
                    self.metrics.fu_wait_events += 1;
                    return Ok(IssueOutcome::Blocked);
                }
                let data = data.clone();
                let response = ResponseResult::WriteAck;
                let effect = self.arch.memory_effect(&pending, physical, &response);
                let commit = pending
                    .complete(riscv::Response::WriteAck)
                    .expect("buffered store completes");
                self.lsq.complete_issue(seq);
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
            self.store_set.issued_store(entry.pc, seq);
        }
        self.memory_order_violation(seq, entry.pc, physical.0, size, at);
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
        let mut cursor = iq::IssueCursor::default();
        let mut memory_cursor = None;
        self.memory_units_used = 0;
        self.load_ports_used = 0;
        self.store_ports_used = 0;
        while self.executing.front().is_some_and(|e| e.due <= at) {
            let execution = self.executing.pop_front().unwrap();
            match execution.operation {
                ExecutionOp::Compute(entry, operands) => self.execute_entry(at, entry, operands)?,
                ExecutionOp::Memory => {
                    let seq = execution.seq;
                    self.lsq.begin_execution(seq);
                    let entry = self.lsq.issue(seq).expect("scheduled memory instruction");
                    self.execute_memory(at, seq, entry, actions)?;
                }
            }
        }
        if self.config.issue_to_execute_delay > 0 {
            self.writeback_step(at);
        }
        while issued < self.config.issue_width.get() {
            let candidate = self.iq.oldest_ready(&mut cursor, &self.phys_ready);
            let memory = self.lsq.next_ready_after(memory_cursor, &self.phys_ready);
            let outcome = if let Some(entry) = candidate
                && memory.is_none_or(|seq| entry.seq < seq)
            {
                let outcome = self.issue_iq_entry(at, entry)?;
                if matches!(outcome, IssueOutcome::Blocked) {
                    cursor.skip(entry.class);
                }
                outcome
            } else if let Some(seq) = memory {
                memory_cursor = Some(seq);
                self.issue_memory_entry(at, seq, actions)?
            } else {
                break;
            };
            if !matches!(outcome, IssueOutcome::Blocked) {
                issued += 1;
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
