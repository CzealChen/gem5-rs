use super::*;

pub(super) struct Execution {
    due: u64,
    fu_completion: bool,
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
    fn schedule_execution(&mut self, at: u64, seq: u64, operation: ExecutionOp, latency: usize) {
        let due = self.after(
            at,
            self.config
                .issue_to_execute_delay
                .saturating_add(latency - 1),
        );
        let index = self
            .executing
            .partition_point(|prior| prior.due < due || (prior.due == due && !prior.fu_completion));
        self.executing.insert(
            index,
            Execution {
                due,
                seq,
                operation,
                fu_completion: latency > 1,
            },
        );
    }

    pub(super) fn schedule_writeback(
        &mut self,
        at: u64,
        seq: u64,
        writeback: PendingWriteback,
        latency: usize,
    ) {
        let ready = self.after(at, latency);
        self.pending_writebacks.send(ready, (seq, writeback));
    }

    pub(super) fn writeback_step(&mut self, at: u64) {
        let mut written = 0;
        while written < self.config.wb_width.get()
            && let Some((seq, writeback)) = self.pending_writebacks.pop_ready(at)
        {
            if self
                .rob
                .get(&seq)
                .is_some_and(|entry| entry.awaiting_writeback())
            {
                let failed = writeback.fault.is_some();
                self.complete_register(at, seq, &writeback.commit, writeback.fault);
                self.lsq.complete_issue(seq);
                if !failed && let Some(entry) = self.rob.get_mut(&seq) {
                    entry.effect = writeback.effect;
                    entry.exit_code = writeback.exit_code;
                }
                self.metrics.writebacks += 1;
                written += 1;
            }
        }
        if self.pending_writebacks.ready(at) {
            self.metrics.writeback_stalled_cycles += 1;
        }
    }

    pub(crate) fn iew_dispatch_step(&mut self, at: u64) {
        let mut dispatched = 0;
        while dispatched < self.config.dispatch_width.get() {
            let Some(entry) = self.dispatch_queue.pop_ready(at) else {
                break;
            };
            let seq = entry.seq();
            let rob = self
                .rob
                .get_mut(&seq)
                .expect("dispatch requires ROB reservation");
            if rob.memory_barrier {
                self.mem_dep.insert_barrier(seq);
            }
            if rob.gate == CommitGate::AwaitDispatch {
                rob.gate = if self.config.commit_to_iew_delay == 0 {
                    CommitGate::Authorized(at)
                } else {
                    CommitGate::AwaitCommit(at)
                };
            }
            match entry {
                DispatchEntry::Iq(entry) => self.iq.push(entry, self.rename.ready()),
                DispatchEntry::Memory(memory) => {
                    self.iq
                        .push_memory(memory.seq, memory.sources, self.rename.ready());
                    let predicted = self.mem_dep.dispatch(memory.pc, memory.seq, memory.kind);
                    self.metrics.store_set_predictions += u64::from(predicted);
                    match memory.kind {
                        MemoryKind::Load => self.lsq.allocate_load(
                            memory.seq,
                            memory.pc,
                            memory.word,
                            memory.sources,
                        ),
                        MemoryKind::Store => self.lsq.allocate_store(
                            memory.seq,
                            memory.pc,
                            memory.word,
                            memory.sources,
                        ),
                        MemoryKind::LoadReserved => self.lsq.allocate_reserved(
                            memory.seq,
                            memory.pc,
                            memory.word,
                            memory.sources,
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
        let rob = &self.rob[&candidate.seq];
        if rob.gate != CommitGate::Open
            && (self.rob.head(at) != Some(candidate.seq)
                || self.stores.len() != 0
                || !rob.gate.allows(at))
        {
            return Ok(IssueOutcome::Blocked);
        }
        let serializing = rob.serializing;
        let Some(latency) = self.fu_pool.reserve(candidate.class, at) else {
            self.metrics.fu_wait_events += 1;
            return Ok(IssueOutcome::Blocked);
        };
        let entry = self.iq.take(candidate);
        let operands = self.rename.read_sources(entry.sources);
        self.rename.release_sources(entry.sources);
        if self.config.issue_to_execute_delay == 0 && (!serializing || latency == 1) {
            self.execute_entry(at, entry, operands, latency)?;
        } else {
            self.schedule_execution(
                at,
                entry.seq,
                ExecutionOp::Compute(entry, operands),
                latency,
            );
        }
        Ok(IssueOutcome::Issued)
    }

    fn fault_memory_entry(&mut self, at: u64, seq: u64, pc: u64, word: u32, fault: riscv::Fault) {
        self.lsq.complete_issue(seq);
        let sources = self.lsq.take_sources(seq);
        self.rename.release_sources(sources);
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
    }

    pub(crate) fn snoop(&mut self, address: crate::address::PhysicalAddress, size: usize, at: u64) {
        if size != 0
            && let Some(victim) = self.lsq.snoop(address, size, self.access.as_deref())
        {
            let before = self.stage_usage();
            self.replay_load(victim, at, None);
            self.report_releases(at, before);
        }
    }

    pub(super) fn replay_load(&mut self, victim: u64, at: u64, conflict: Option<(u64, u64)>) {
        if self.rob.contains_key(&victim) && !self.recovery.pending(victim) {
            if let Some((store_pc, load_pc)) = conflict {
                self.mem_dep.violation(store_pc, load_pc, at);
            }
            self.metrics.memory_order_violations += 1;
            self.redirect(victim, Redirect::Replay, at);
        }
    }

    fn record_load_access(&mut self, seq: u64, effective: VirtualAddress, size: usize, at: u64) {
        self.lsq.set_load_access(seq, effective, size);
        if let Some(victim) = self
            .lsq
            .check_load_order(seq, self.config.lsq_dep_check_shift)
        {
            self.replay_load(victim, at, None);
        }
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
        let head = self.rob.head(at) == Some(seq);
        if self.mem_dep.waiting_for_store(seq) {
            self.metrics.store_set_wait_events += 1;
            return Ok(IssueOutcome::Blocked);
        }
        if !self.rob[&seq].gate.allows(at) {
            return Ok(IssueOutcome::Blocked);
        }
        if self.mem_dep.waiting_for_barrier(seq) {
            self.metrics.memory_order_wait_events += 1;
            return Ok(IssueOutcome::Blocked);
        }
        if kind == MemoryKind::Load {
            if self.lsq.older_ordered_access(seq) {
                self.metrics.memory_order_wait_events += 1;
                return Ok(IssueOutcome::Blocked);
            }
        } else if !head && (kind != MemoryKind::Store || self.arch.machine.is_some()) {
            return Ok(IssueOutcome::Blocked);
        }
        if !self.fu_pool.reserve_memory_unit() {
            return Ok(IssueOutcome::Blocked);
        }
        if self.config.issue_to_execute_delay > 0 {
            self.lsq.schedule(seq);
            self.schedule_execution(at, seq, ExecutionOp::Memory, 1);
            return Ok(IssueOutcome::Issued);
        }
        let outcome = self.execute_memory(at, seq, entry, actions)?;
        if matches!(outcome, IssueOutcome::Blocked) {
            self.fu_pool.release_memory_unit();
        }
        Ok(outcome)
    }

    fn reserve_data_port(&mut self, seq: u64, access: MemoryAccess) -> bool {
        if self.ports.data_blocked() {
            self.iq.wait_for_port(seq);
            return false;
        }
        self.fu_pool.reserve_port(access)
    }

    fn execute_memory(
        &mut self,
        at: u64,
        seq: u64,
        entry: lsq::MemoryIssue,
        actions: &mut Vec<SourceAction>,
    ) -> Result<IssueOutcome, Fault> {
        let kind = entry.kind;
        let head = self.rob.head(at) == Some(seq);
        if kind == MemoryKind::Load && self.lsq.older_ordered_access(seq) {
            self.metrics.memory_order_wait_events += 1;
            return Ok(IssueOutcome::Blocked);
        }
        let instruction = Decoded::new(entry.word);
        let memory_fu = match kind {
            MemoryKind::Load | MemoryKind::LoadReserved => MemoryAccess::Load,
            MemoryKind::Store | MemoryKind::Atomic => MemoryAccess::Store,
        };
        let operands = self.rename.read_sources(entry.sources);
        let pending = match instruction.execute(entry.pc, operands) {
            Ok(Step::Memory(pending)) => pending,
            Ok(Step::Commit(commit)) => {
                self.lsq.complete_issue(seq);
                let sources = self.lsq.take_sources(seq);
                self.rename.release_sources(sources);
                self.complete_register(at, seq, &commit, None);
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
                    self.send_walk(at, seq, walk, address, operation, actions);
                    return Ok(IssueOutcome::Issued);
                }
                Translation::Busy | Translation::Stale => {
                    return Ok(IssueOutcome::Blocked);
                }
            },
        };
        let (address, size, _) = pending.location();
        let effective = VirtualAddress(address);
        let policy = self.access_policy(physical, size);
        let ordered = match kind {
            MemoryKind::Load => policy.read == ReadPolicy::Response,
            MemoryKind::Store => policy.write == WritePolicy::Response,
            MemoryKind::Atomic | MemoryKind::LoadReserved => true,
        };
        if ordered {
            if kind == MemoryKind::Load {
                self.lsq.mark_load_ordered(seq);
            } else if kind == MemoryKind::Store {
                self.lsq.mark_store_ordered(seq);
                self.mem_dep.resolve_store(seq);
            }
            if self.config.commit_to_iew_delay != 0 && self.rob[&seq].gate == CommitGate::Open {
                let ready = self.after(at, self.config.iew_to_commit_delay);
                self.rob.get_mut(&seq).unwrap().gate = CommitGate::AwaitCommit(ready);
                if kind == MemoryKind::Store {
                    self.lsq.stage_write(seq, pending, physical);
                    let sources = self.lsq.take_sources(seq);
                    self.rename.release_sources(sources);
                    self.mem_dep.issued_store(seq);
                    self.memory_order_violation(seq, entry.pc, effective, size, at);
                }
                return Ok(IssueOutcome::Issued);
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
                    self.metrics.load_forwarded += 1;
                    let response = ResponseResult::ReadData(data.into());
                    let effect = self.arch.memory_effect(&pending, physical, &response);
                    let commit = pending
                        .complete(riscv::Response::from_memory(&response).0)
                        .expect("forwarded load completes");
                    self.lsq.mark_issued(seq);
                    let sources = self.lsq.take_sources(seq);
                    self.rename.release_sources(sources);
                    self.record_load_access(seq, effective, size, at);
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
                    if !self.reserve_data_port(seq, memory_fu) {
                        return Ok(IssueOutcome::Blocked);
                    }
                    self.record_load_access(seq, effective, size, at);
                    self.lsq.mark_issued(seq);
                    let sources = self.lsq.take_sources(seq);
                    self.rename.release_sources(sources);
                    self.send_memory(at, seq, pending, physical, actions);
                    return Ok(IssueOutcome::Issued);
                }
            }
        }
        if kind == MemoryKind::Store
            && policy.write == WritePolicy::Buffered
            && let Access::Write { data, .. } = pending.access()
        {
            let data = data.clone();
            let response = ResponseResult::WriteAck;
            let effect = self.arch.memory_effect(&pending, physical, &response);
            let commit = pending
                .complete(riscv::Response::WriteAck)
                .expect("buffered store completes");
            self.lsq.complete_issue(seq);
            let sources = self.lsq.take_sources(seq);
            self.rename.release_sources(sources);
            self.complete_register(at, seq, &commit, None);
            if let Some(rob) = self.rob.get_mut(&seq) {
                rob.effect = effect;
            }
            self.lsq.set_store_data(seq, physical, data);
            self.mem_dep.issued_store(seq);
            self.memory_order_violation(seq, entry.pc, effective, size, at);
            return Ok(IssueOutcome::Issued);
        }
        if !self.reserve_data_port(seq, memory_fu) {
            return Ok(IssueOutcome::Blocked);
        }
        if kind != MemoryKind::LoadReserved {
            self.mem_dep.issued_store(seq);
            self.memory_order_violation(seq, entry.pc, effective, size, at);
        }
        self.lsq.mark_issued(seq);
        let sources = self.lsq.take_sources(seq);
        self.rename.release_sources(sources);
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
        self.fu_pool.begin_cycle();
        if let Some(seq) = self.rob.head(at)
            && matches!(self.rob[&seq].gate, CommitGate::Authorized(due) if at >= due)
            && self.request_slot_available()
            && !self.ports.data_blocked()
            && let Some((pending, physical)) = self.lsq.take_write(seq)
        {
            self.fu_pool.use_store_port();
            self.send_memory(at, seq, pending, physical, actions);
        }
        while self.executing.front().is_some_and(|e| e.due <= at) {
            let execution = self.executing.pop_front().unwrap();
            match execution.operation {
                ExecutionOp::Compute(entry, operands) => {
                    self.execute_entry(at, entry, operands, 0)?
                }
                ExecutionOp::Memory => {
                    let seq = execution.seq;
                    self.lsq.begin_execution(seq);
                    let entry = self.lsq.issue(seq).expect("scheduled memory instruction");
                    self.execute_memory(at, seq, entry, actions)?;
                    if self.lsq.can_retry(seq) {
                        self.iq.resume_memory(seq);
                    }
                }
            }
        }
        if self.config.issue_to_execute_delay > 0 {
            self.writeback_step(at);
        }
        while issued < self.config.issue_width.get() {
            let candidate = self
                .iq
                .oldest_ready(&cursor)
                .filter(|entry| self.rob.contains_key(&entry.seq));
            let memory = self
                .iq
                .next_memory(memory_cursor)
                .filter(|seq| self.rob.contains_key(seq));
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
                let outcome = self.issue_memory_entry(at, seq, actions)?;
                if !self.lsq.can_retry(seq) {
                    self.iq.suspend_memory(seq);
                }
                outcome
            } else {
                break;
            };
            if !matches!(outcome, IssueOutcome::Blocked) {
                issued += 1;
            }
        }
        self.metrics.issued += issued as u64;
        self.fu_pool.record_usage(at, &mut self.metrics);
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
