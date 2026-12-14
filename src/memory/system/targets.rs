use super::*;

impl<'a> Mounted<'a> {
    pub(super) fn schedule_wake(
        &mut self,
        queue: &mut Queue<Event>,
        base: u64,
        at: Tick,
        requested: TargetPhase,
        admission_phase: usize,
    ) -> Result<(), String> {
        if self.scheduled_wakes.contains(&at) {
            return Ok(());
        }
        let phase = if requested == TargetPhase::Admission && at == queue.now() {
            TargetPhase::Admission
        } else {
            TargetPhase::Timed
        };
        let numeric = match phase {
            TargetPhase::Admission => admission_phase,
            TargetPhase::Timed => usize::from(COMPLETE),
        };
        queue.schedule_phase(at, numeric, Event::TargetWake { base, phase })?;
        self.scheduled_wakes.insert(at);
        Ok(())
    }
}

impl System<'_> {
    pub(super) fn enqueue_target(
        &mut self,
        tx: usize,
        target: Result<u64, Fault>,
    ) -> Result<(), String> {
        let checked = target.and_then(|base| {
            self.check_target_access(base, &self.transactions[&tx].record.request)?;
            Ok(base)
        });
        match checked {
            Ok(base) => {
                self.routes.get_mut(&base).unwrap().pending.push(tx);
                self.schedule_arbitration(base)
            }
            Err(fault) => {
                if self.trace && self.transactions[&tx].record.accepted_at.is_none() {
                    self.transactions
                        .get_mut(&tx)
                        .expect("live transaction")
                        .record
                        .attempts
                        .push(self.queue.now().0);
                }
                self.record_direct_acceptance(tx, target.is_ok());
                self.accept_fault(tx, fault)
            }
        }
    }

    fn record_direct_acceptance(&mut self, tx: usize, forwarded: bool) {
        let request = &self.transactions[&tx].record.request;
        if self.network.enters_direct_router(request.source) {
            self.direct_stats.accepted += 1;
            self.direct_stats.forwarded += u64::from(forwarded);
            self.direct_stats.request_bytes += request.operation.payload_bytes();
        }
    }

    fn schedule_arbitration(&mut self, base: u64) -> Result<(), String> {
        let now = self.queue.now();
        let route = self.routes.get_mut(&base).unwrap();
        if !route.arbitrate_scheduled && !route.pending.is_empty() {
            let at = route.target.earliest_send(now)?;
            route.arbitrate_scheduled = true;
            self.queue
                .schedule_phase(at, self.target_phase, Event::Arbitrate(base))?;
        }
        Ok(())
    }

    fn schedule_target_wake(
        &mut self,
        base: u64,
        wake_at: Option<Tick>,
        requested: TargetPhase,
    ) -> Result<(), String> {
        let Some(at) = wake_at else {
            return Ok(());
        };
        let admission_phase = self.target_phase;
        self.routes.get_mut(&base).unwrap().schedule_wake(
            &mut self.queue,
            base,
            at,
            requested,
            admission_phase,
        )
    }

    pub(super) fn arbitrate(&mut self, base: u64) -> Result<(), String> {
        let at = self.queue.now().0;
        let (pending, retry_waiters, mut cursor) = {
            let route = self.routes.get_mut(&base).unwrap();
            route.arbitrate_scheduled = false;
            (
                std::mem::take(&mut route.pending),
                std::mem::take(&mut route.retry_ready),
                route.next_port,
            )
        };
        let mut ready = BTreeMap::<usize, VecDeque<usize>>::new();
        let mut blocked = Vec::new();
        for tx in pending {
            let record = &mut self
                .transactions
                .get_mut(&tx)
                .expect("live transaction")
                .record;
            let retry = self.ram_waiters.contains(&tx);
            if !retry || retry_waiters {
                self.routes.get_mut(&base).unwrap().stats.retries += u64::from(retry);
                if self.network.enters_direct_router(record.request.source) {
                    self.direct_stats.retries += u64::from(retry);
                }
                self.stats.retries += u64::from(retry);
                if retry && self.trace {
                    record.retries.push(at);
                }
                if self.trace {
                    record.attempts.push(at);
                }
                self.ram_waiters.insert(tx);
                ready
                    .entry(if self.network.hops.is_empty() {
                        self.ranks[&record.request.source]
                    } else {
                        0
                    })
                    .or_default()
                    .push_back(tx);
            } else {
                blocked.push(tx);
            }
        }

        let mut deferred_completions = Vec::new();
        let mut wake_at: Option<Tick> = None;
        let mut retry_signaled = false;
        while !ready.is_empty() {
            let (&rank, _) = ready
                .range(cursor..)
                .next()
                .or_else(|| ready.first_key_value())
                .unwrap();
            let txs = ready.get_mut(&rank).unwrap();
            let tx = txs.pop_front().unwrap();
            if txs.is_empty() {
                ready.remove(&rank);
            }
            let request = &self.transactions[&tx].record.request;
            let offset = (request.address.0 - base) as usize;
            let id = TargetRequestId(tx as u64);
            let mut ctx = TargetContext::new(Tick(at));
            let outcome = self
                .routes
                .get_mut(&base)
                .unwrap()
                .target
                .try_send(id, offset, request, &mut ctx)?;
            if let Some(next) = ctx.next_wake {
                wake_at = Some(match wake_at {
                    Some(current) => current.min(next),
                    None => next,
                });
            }
            retry_signaled |= ctx.retry_ready;
            match outcome {
                TargetSend::Accepted => {
                    if self.trace && self.transactions[&tx].record.accepted_at.is_some() {
                        self.transactions
                            .get_mut(&tx)
                            .expect("live transaction")
                            .record
                            .attempts
                            .pop();
                    }
                    self.accept_target(tx, base, id, at)?;
                    deferred_completions.extend(ctx.completions);
                    cursor = (rank + 1) % self.ranks.len();
                }
                TargetSend::Rejected => {
                    if !ctx.completions.is_empty() {
                        return Err("target emitted completion for a rejected request".into());
                    }
                    let route = self.routes.get_mut(&base).unwrap();
                    route.stats.rejected += 1;
                    if self.network.enters_direct_router(request.source) {
                        self.direct_stats.rejected += 1;
                    }
                    self.stats.rejected += 1;
                    blocked.push(tx);
                    continue;
                }
                TargetSend::Fault(fault) => {
                    if !ctx.completions.is_empty() {
                        return Err("target emitted completion for a faulted request".into());
                    }
                    self.accept_fault(tx, fault)?;
                }
            }
            self.ram_waiters.remove(&tx);
            self.record_direct_acceptance(tx, true);
        }
        {
            let route = self.routes.get_mut(&base).unwrap();
            route.pending = blocked;
            route.next_port = cursor;
        }
        self.schedule_target_wake(base, wake_at, TargetPhase::Admission)?;
        for TargetCompletionEvent { id, completion } in deferred_completions {
            self.defer_target_completion(base, id, completion)?;
        }
        if retry_signaled {
            self.routes.get_mut(&base).unwrap().retry_ready = true;
            self.schedule_arbitration(base)?;
        }
        Ok(())
    }

    fn accept_target(
        &mut self,
        tx: usize,
        base: u64,
        id: TargetRequestId,
        at: u64,
    ) -> Result<(), String> {
        self.payloads.remove(&tx);
        self.record_acceptance(tx, at);
        if self
            .in_target
            .insert(
                id,
                TargetInFlight {
                    base,
                    tx,
                    accepted_at: at,
                },
            )
            .is_some()
        {
            return Err(format!("duplicate in-flight target request id {}", id.0));
        }
        self.routes.get_mut(&base).unwrap().stats.accepted += 1;
        Ok(())
    }

    fn defer_target_completion(
        &mut self,
        base: u64,
        id: TargetRequestId,
        completion: TargetCompletion,
    ) -> Result<(), String> {
        let at = self.queue.now().0;
        let deliver_at = at
            .checked_add(1)
            .ok_or_else(|| format!("synchronous completion tick overflow at {at}"))?;
        self.queue.schedule(
            Tick(deliver_at),
            COMPLETE,
            Event::TargetComplete {
                base,
                id,
                completion,
            },
        )
    }

    fn apply_target_context(
        &mut self,
        base: u64,
        ctx: TargetContext,
        phase: TargetPhase,
    ) -> Result<(), String> {
        self.schedule_target_wake(base, ctx.next_wake, phase)?;
        for TargetCompletionEvent { id, completion } in ctx.completions {
            match phase {
                TargetPhase::Timed => self.complete_target(base, id, completion)?,
                TargetPhase::Admission => self.defer_target_completion(base, id, completion)?,
            }
        }
        for source in ctx.source_wakes {
            if !self.sources.contains_key(&source) {
                return Err(format!("target at {base:#x} woke unbound source {source}"));
            }
            self.schedule_wake(self.queue.now(), Event::Wake(source))?;
        }
        if ctx.retry_ready {
            self.routes.get_mut(&base).unwrap().retry_ready = true;
            self.schedule_arbitration(base)?;
        }
        Ok(())
    }

    pub(super) fn begin_drain_targets(&mut self, at: Tick) -> Result<(), String> {
        let bases: Vec<u64> = self.routes.keys().copied().collect();
        for base in bases {
            let mut ctx = TargetContext::new(at);
            self.routes
                .get_mut(&base)
                .unwrap()
                .target
                .begin_drain(&mut ctx)?;
            self.apply_target_context(base, ctx, TargetPhase::Timed)?;
        }
        Ok(())
    }

    pub(super) fn target_wake(&mut self, base: u64, phase: TargetPhase) -> Result<(), String> {
        let at = self.queue.now();
        let mut ctx = TargetContext::new(at);
        {
            let route = self.routes.get_mut(&base).unwrap();
            route.scheduled_wakes.remove(&at);
            route.target.advance(&mut ctx)?;
        }
        self.apply_target_context(base, ctx, phase)
    }

    pub(super) fn complete_target(
        &mut self,
        base: u64,
        id: TargetRequestId,
        completion: TargetCompletion,
    ) -> Result<(), String> {
        if matches!(completion, TargetCompletion::Functional(_)) && self.ram_busy() {
            let next = self
                .queue
                .next_tick()
                .ok_or("pending RAM access without scheduled progress")?;
            if next == self.queue.now() {
                return self.defer_target_completion(base, id, completion);
            }
            return self.queue.schedule(
                next,
                COMPLETE,
                Event::TargetComplete {
                    base,
                    id,
                    completion,
                },
            );
        }
        let Some(entry) = self.in_target.remove(&id) else {
            return Err(format!(
                "duplicate or unknown completion for target request {}",
                id.0
            ));
        };
        if entry.base != base {
            return Err(format!(
                "target at {base:#x} completed request {} belonging to {:#x}",
                id.0, entry.base
            ));
        }
        let (mut result, mut exit) = match completion {
            TargetCompletion::Respond(result) => (result, None),
            TargetCompletion::Functional(service) => (service(&mut self.device_memory()?), None),
            TargetCompletion::Exit(code) => (ResponseResult::WriteAck, Some(code)),
        };
        let at = self.queue.now().0;
        let record = &self.transactions[&entry.tx].record;
        let request = &record.request;
        request
            .operation
            .validate_response(&result)
            .map_err(|reason| {
                format!(
                    "invalid target response at {base:#x} for request {} at {:#x}: {reason}",
                    id.0, request.address.0
                )
            })?;
        let arrived_at = record.arrived_at;
        let route = self.routes.get_mut(&base).unwrap();
        route.stats.completed += 1;
        route.stats.service_ticks = route
            .stats
            .service_ticks
            .checked_add(at - entry.accepted_at)
            .ok_or("target service tick counter overflow")?;
        route.stats.completion_latency_ticks = route
            .stats
            .completion_latency_ticks
            .checked_add(at - arrived_at)
            .ok_or("target latency counter overflow")?;
        if exit.is_some() {
            if self.exit_latched {
                exit = None;
                result = ResponseResult::Fault(Fault::ExitAlreadyRequested);
            } else {
                self.exit_latched = true;
            }
        }
        self.finish_completion(entry.tx, result, exit)
    }
}
