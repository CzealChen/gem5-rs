use super::*;

impl OutOfOrderCore {
    pub(super) fn fetch_step(&mut self, at: u64, actions: &mut Vec<SourceAction>) {
        if self.lifecycle.stopped() {
            return;
        }
        let mut budget = self.config.fetch_width.get();
        if self.deliver_fetches(at, &mut budget) {
            return;
        }
        if self.lifecycle.paused() {
            self.fetch_buffer.clear();
            self.metrics.fetch_paused_cycles += 1;
            return;
        }
        if self.serial_pending {
            self.metrics.serializing_cycles += 1;
            return;
        }
        if at < self.fetch_hold_until {
            self.metrics.restart_wait_cycles += 1;
            return;
        }
        if !self.fetch_pending.is_empty()
            || !self.request_slot_available()
            || self.ports.fetch_blocked()
        {
            self.metrics.fetch_wait_cycles += 1;
            self.metrics.fetch_walk_wait_cycles += u64::from(
                self.fetch_pending
                    .front()
                    .is_some_and(|pending| pending.walk.is_some()),
            );
            return;
        }
        let available = self.fetch_capacity();
        if available == 0 || !self.ftq.has_space() {
            self.metrics.fetch_queue_full_cycles += 1;
            return;
        }
        if self.fetch_buffer.word(self.fetch_pc).is_some() {
            if budget != self.config.fetch_width.get() {
                return;
            }
            let instructions = self.predict_block(available);
            assert!(self.ftq.push(FetchTarget {
                instructions: instructions.into()
            }));
            self.deliver_fetches(at, &mut budget);
            if self.fetch_buffer.word(self.fetch_pc).is_some()
                || self.fetch_capacity() == 0
                || !self.ftq.has_space()
            {
                return;
            }
        }
        self.fetch_buffer.clear();
        if let Some(ready) = self.fetch_lookup_ready {
            if at < ready {
                self.metrics.fetch_lookup_wait_cycles += 1;
                return;
            }
            self.fetch_lookup_ready = None;
        } else {
            let Some(ready) = self
                .arch
                .lookup_tick(at, self.cycle, riscv::AccessKind::Fetch)
            else {
                actions.push(SourceAction::Stop("fetch lookup tick overflow".into()));
                self.lifecycle.stop();
                return;
            };
            if at < ready {
                self.fetch_lookup_ready = Some(ready);
                self.metrics.fetch_lookup_wait_cycles += 1;
                return;
            }
        }
        let pc = self.fetch_pc;
        let translation = self.arch.fetch_translation(pc, at);
        self.begin_fetch_translation(at, pc, translation, actions);
        self.deliver_fetches(at, &mut budget);
    }

    fn deliver_fetches(&mut self, at: u64, budget: &mut usize) -> bool {
        self.complete_fetches(at);
        let blocked = self.decode_to_fetch.blocked(at);
        while *budget > 0 && !blocked {
            if !self.fetch_queue.has_space() {
                break;
            }
            let fetched = {
                let Some(target) = self.ftq.front_mut() else {
                    break;
                };
                let Some(fetched) = target.instructions.pop_front() else {
                    break;
                };
                fetched
            };
            assert!(self.fetch_queue.push(at, fetched), "fetch queue capacity");
            self.metrics.fetched += 1;
            self.ftq.remove_empty_front();
            *budget -= 1;
        }
        let waiting = self
            .fetch_pending
            .front()
            .is_some_and(|pending| pending.fault_due.is_some_and(|due| at < due));
        self.metrics.fetch_trap_wait_cycles += u64::from(waiting);
        waiting
    }

    fn fetch_capacity(&self) -> usize {
        self.config.fetch_depth.get().saturating_sub(
            self.fetch_queue.len() + self.decode_queue.len() + self.ftq.instructions_len(),
        )
    }

    fn predict_block(&mut self, available: usize) -> Vec<Fetched> {
        let count = available.min(self.config.fetch_width.get());
        let mut fetched = Vec::new();
        for _ in 0..count {
            let pc = self.fetch_pc;
            let Some(word) = self.fetch_buffer.word(pc) else {
                break;
            };
            let instruction = Decoded::new(word);
            let (prediction, history_before) =
                self.predictor.predict_and_speculate(pc, &instruction);
            fetched.push(Fetched {
                pc,
                prediction,
                word: Ok(word),
                history_before,
            });
            self.fetch_pc = prediction.next;
            if prediction.taken {
                break;
            }
        }
        fetched
    }

    fn request_block(
        &mut self,
        pending: &mut FetchPending,
        at: u64,
        physical: crate::address::PhysicalAddress,
        actions: &mut Vec<SourceAction>,
    ) {
        let limit = self.config.fetch_buffer_bytes.get().min(4096);
        let mut size = 1usize << limit.ilog2();
        if let Some(access) = &self.instruction_access {
            size = access.fetch_size(physical, size);
        }
        let address = loop {
            let base = physical.0 & !(size as u64 - 1);
            if size == 4
                || self.arch.machine.as_ref().is_none_or(|machine| {
                    machine
                        .check_access(pending.pc, base, size, riscv::AccessKind::Fetch)
                        .is_ok()
                })
            {
                break crate::address::PhysicalAddress(base);
            }
            size /= 2;
        };
        let id = self.requests.allocate();
        pending.size = size;
        pending.id = Some(id);
        actions.push(SourceAction::Send {
            at,
            id,
            address,
            operation: Operation::Fetch { size },
        });
    }

    fn begin_fetch_translation(
        &mut self,
        at: u64,
        pc: u64,
        translation: Translation,
        actions: &mut Vec<SourceAction>,
    ) {
        let mut pending = FetchPending {
            fault_due: None,
            id: None,
            pc,
            generation: self.fetch_generation,
            walk: None,
            size: 0,
            result: None,
        };
        if self.advance_fetch_translation(&mut pending, at, translation, actions) {
            self.fetch_pending.push_back(pending);
        }
    }

    pub(super) fn advance_fetch_translation(
        &mut self,
        pending: &mut FetchPending,
        at: u64,
        translation: Translation,
        actions: &mut Vec<SourceAction>,
    ) -> bool {
        match translation {
            Translation::Physical(address) => self.request_block(pending, at, address, actions),
            Translation::Fault(fault) => self.fetch_fault(pending, isa_fault(fault, None)),
            Translation::Walk(walk, address, operation) => {
                let id = self.requests.allocate();
                actions.push(SourceAction::Send {
                    at,
                    id,
                    address,
                    operation,
                });
                pending.id = Some(id);
                pending.walk = Some(walk);
            }
            Translation::Busy | Translation::Stale => return false,
        }
        true
    }

    fn fetch_fault(&mut self, pending: &mut FetchPending, fault: Fault) {
        let pc = pending.pc;
        pending.id = None;
        pending.result = Some(vec![Fetched {
            pc,
            prediction: self.predictor.lookup(pc),
            word: Err(fault),
            history_before: self.predictor.history_mark(),
        }]);
        self.fetch_pc = pc.wrapping_add(4);
    }

    pub(super) fn complete_fetches(&mut self, at: u64) {
        while let Some(pending) = self.fetch_pending.front_mut() {
            let Some(result) = &pending.result else { break };
            if result.first().is_some_and(|fetch| fetch.word.is_err()) {
                let due = pending.fault_due.get_or_insert_with(|| {
                    at.saturating_add(
                        self.cycle
                            .period()
                            .0
                            .saturating_mul(self.config.fetch_trap_latency as u64),
                    )
                });
                if at < *due {
                    break;
                }
            }
            if !self.ftq.has_space() {
                break;
            }
            let pending = self.fetch_pending.pop_front().unwrap();
            let instructions = VecDeque::from(pending.result.expect("completed fetch"));
            assert!(
                self.ftq.push(FetchTarget { instructions }),
                "fetch target queue capacity"
            );
        }
    }

    pub(super) fn discard_fetch_pending(&mut self) {
        for pending in self.fetch_pending.drain(..) {
            if let Some(id) = pending.id {
                self.fetch_withdrawals.push(id);
                self.cancelled_requests.insert(id, pending.walk);
            }
        }
    }

    pub(super) fn complete_fetch_slot(
        &mut self,
        pending: &mut FetchPending,
        result: &ResponseResult,
    ) {
        let (response, target) = riscv::Response::from_memory(result);
        if let riscv::Response::ReadData(bytes) = &response
            && bytes.len() == pending.size
        {
            let base = pending.pc & !(pending.size as u64 - 1);
            assert!(self.fetch_buffer.fill(base, bytes));
            pending.result = Some(self.predict_block(self.fetch_capacity()));
            return;
        }
        match riscv::finish_fetch(pending.pc, response) {
            Err(fault) => self.fetch_fault(pending, isa_fault(fault, target)),
            Ok(_) => panic!("fetch response length does not match request"),
        }
    }
}
