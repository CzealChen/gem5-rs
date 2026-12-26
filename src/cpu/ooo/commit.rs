use super::*;

enum SerializedOutcome {
    Pending,
    Ready,
}

impl OutOfOrderCore {
    pub(super) fn trap_waiting(&mut self, at: u64) -> bool {
        let ready = self.trap_ready_at.get_or_insert_with(|| {
            at.saturating_add(
                self.cycle
                    .period()
                    .0
                    .saturating_mul(self.config.trap_latency as u64),
            )
        });
        if at < *ready {
            self.metrics.trap_wait_cycles += 1;
            true
        } else {
            self.trap_ready_at = None;
            false
        }
    }

    pub(super) fn delay_fetch_after_commit(&mut self, at: u64) {
        let hold = at.saturating_add(
            self.cycle
                .period()
                .0
                .saturating_mul(self.config.commit_to_fetch_delay as u64),
        );
        self.fetch_hold_until = self.fetch_hold_until.max(hold);
    }

    pub(super) fn commit_step(
        &mut self,
        at: u64,
        actions: &mut Vec<SourceAction>,
    ) -> Result<bool, Fault> {
        if self.accept_squash(at) || self.rob.squashing() {
            return Ok(false);
        }
        let mut committed = 0;
        let mut waiting_interrupt = false;
        while committed < self.config.commit_width.get() && !self.lifecycle.stopped() {
            if self.rob.skip_marked() {
                continue;
            }
            if self
                .rob
                .head(at)
                .is_some_and(|seq| self.recovery.pending(seq))
            {
                break;
            }
            let Some((seq, mut entry)) = self.rob.take_head(at) else {
                break;
            };
            if entry.fault.is_none()
                && entry.serializing
                && entry.gate == CommitGate::Open
                && !entry.ready()
            {
                match self.serialized_commit(at, seq, &mut entry, actions)? {
                    SerializedOutcome::Pending => {
                        self.rob.restore_head(seq, entry);
                        break;
                    }
                    SerializedOutcome::Ready => (),
                }
            }
            if !entry.ready() {
                if let CommitGate::AwaitCommit(ready) = entry.gate
                    && ready <= at
                    && committed == 0
                    && self.stores.len() == 0
                {
                    entry.gate = CommitGate::Authorized(self.after_commit_authorization(at));
                }
                self.rob.restore_head(seq, entry);
                break;
            }
            if entry.fault.is_some() && self.trap_waiting(at) {
                self.rob.restore_head(seq, entry);
                break;
            }
            if let Some(fault) = entry.fault.take() {
                if self.arch.handle_fault(&fault)? {
                    self.rob.restore_head(seq, entry);
                    self.redirect(seq, Redirect::Trap, at);
                } else {
                    self.lifecycle.stop();
                    actions.push(self.arch.stop_on_fault(fault));
                }
                break;
            }
            let commit = entry.commit.take().expect("ready entry has a commit");
            let effect = entry.effect.take();
            let training = entry.training;
            let exit = entry.exit_code.take();
            let serial = entry.serializing;
            let service = entry.service;
            let clock = entry.clock;
            if let Err(error) =
                self.arch
                    .retire(at, commit.clone(), effect, &self.timing, service, clock)
            {
                let action = self.arch.stop_on_fault(error);
                self.lifecycle.stop();
                actions.push(action);
                break;
            }
            if let Some(training) = training {
                self.committed_history = self.predictor.retire_branch(
                    entry.pc,
                    commit.next_pc,
                    training,
                    self.committed_history,
                );
            }
            let delay = self.config.commit_to_rename_delay;
            self.rename
                .commit(seq, (delay != 0).then(|| self.after(at, delay)));
            let loads = self.lsq.len_loads();
            self.mem_dep.retire(seq);
            if let Some(store) = self.lsq.commit(seq) {
                self.metrics.stores_committed += 1;
                self.stores.push(at, store.physical.0, store.data);
            } else if self.lsq.len_loads() < loads {
                self.retire_load(at);
            }
            if let Some((begin, mut counters)) = self.arch.roi_boundary.take() {
                let mut boundary = self.metrics.clone();
                boundary.committed += u64::from(begin);
                counters.extend(boundary.counters());
                self.roi_boundary = Some((begin, counters));
            }
            self.metrics.committed += 1;
            committed += 1;
            if self.arch.waiting_since.is_some() {
                self.reset_window();
                actions.push(SourceAction::WaitForInterrupt);
                waiting_interrupt = true;
                break;
            }
            if let Some(stop) = self.arch.retirement_stop(exit) {
                self.lifecycle.stop();
                actions.push(stop);
                if serial {
                    self.reset_window();
                }
                break;
            }
            if serial {
                self.reset_window();
                self.delay_fetch_after_commit(at);
                break;
            }
        }
        Ok(waiting_interrupt)
    }

    fn serialized_commit(
        &mut self,
        at: u64,
        seq: u64,
        entry: &mut DynInst,
        actions: &mut Vec<SourceAction>,
    ) -> Result<SerializedOutcome, Fault> {
        let instruction = Decoded::new(entry.word);
        if self.arch.will_wait_for_interrupt(entry.word, at) && !self.fu_pool.idle(at) {
            return Ok(SerializedOutcome::Pending);
        }
        if (self.arch.machine.is_some() || instruction.fence()) && self.stores.len() > 0 {
            return Ok(SerializedOutcome::Pending);
        }
        if let Some(service) = crate::m5::Operation::decode(entry.word)
            && self.arch.experiment.is_some()
        {
            let commit = self.arch.service(at, entry.pc, service)?;
            entry.commit = Some(commit);
            entry.service = Some(service);
            entry.make_ready();
            return Ok(SerializedOutcome::Ready);
        }
        if instruction.instruction_fence() {
            let commit = match instruction.execute(entry.pc, [0, 0]) {
                Ok(Step::Commit(commit)) => commit,
                _ => {
                    entry.fault = Some(Fault {
                        reason: "unsupported fence instruction".into(),
                        pc: entry.pc,
                        addr: None,
                        architectural: None,
                    });
                    entry.make_ready();
                    return Ok(SerializedOutcome::Ready);
                }
            };
            if entry.sync_id.is_none() {
                let id = self.requests.allocate();
                actions.push(SourceAction::SynchronizeInstructions { id });
                self.timing.instruction_syncs += 1;
                entry.sync_id = Some(id);
                entry.commit = Some(commit);
                self.pending_sync = Some((id, seq));
                return Ok(SerializedOutcome::Pending);
            }
            return Ok(SerializedOutcome::Pending);
        }
        if entry.word & 0x7f == 0x73
            && let Some(machine) = self.arch.machine.as_ref()
        {
            let counters = self.arch.counters(at, self.cycle);
            if let Some(result) =
                machine.prepare(entry.pc, entry.word, &self.arch.registers, counters)
            {
                match result {
                    Ok(prepared) => {
                        let refetch = prepared.effect.refetch();
                        let counters = self.arch.counters(at, self.cycle);
                        let (commit, clock) =
                            prepared.commit(self.arch.machine.as_mut().unwrap(), counters);
                        let next_pc = commit.next_pc;
                        entry.commit = Some(commit);
                        entry.clock = clock;
                        entry.make_ready();
                        if refetch || next_pc != entry.pc.wrapping_add(4) {
                            self.predictor.rewind_all(self.committed_history);
                        }
                        return Ok(SerializedOutcome::Ready);
                    }
                    Err(fault) => {
                        entry.fault = Some(isa_fault(fault, None));
                        entry.make_ready();
                        return Ok(SerializedOutcome::Ready);
                    }
                }
            }
        }
        let operands = instruction.read(&self.arch.registers);
        match instruction.execute(entry.pc, operands) {
            Ok(Step::Commit(commit)) => {
                entry.commit = Some(commit);
                entry.make_ready();
            }
            Ok(Step::Memory(_)) => {
                entry.fault = Some(Fault {
                    reason: "serialized instruction unexpectedly requires memory".into(),
                    pc: entry.pc,
                    addr: None,
                    architectural: None,
                });
                entry.make_ready();
            }
            Err(fault) => {
                entry.fault = Some(isa_fault(fault, None));
                entry.make_ready();
            }
        }
        Ok(SerializedOutcome::Ready)
    }
}
