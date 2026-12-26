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

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Sender {
    Port(SourceId),
    Link { hop: usize, base: u64 },
}

pub(super) type SendPort = fabric::Sender<Result<u64, Fault>>;

impl System<'_> {
    pub(super) fn enqueue_target(
        &mut self,
        tx: usize,
        target: Result<u64, Fault>,
    ) -> Result<(), String> {
        let sender = match (self.transfers.get(&tx).and_then(|t| t.path.last()), target) {
            (Some(path), Ok(base)) => Sender::Link {
                hop: path.hop,
                base,
            },
            _ => Sender::Port(self.transactions[&tx].record.request.source),
        };
        let port = self.target_senders.entry(sender).or_insert_with(|| {
            let limit = match sender {
                Sender::Link { hop, .. } => self.network.hops[hop].capacity,
                Sender::Port(id) => self
                    .caches
                    .get(&id)
                    .map_or_else(|| self.ports.window(id).get(), |cache| cache.output_limit),
            };
            SendPort::new(limit)
        });
        if port.offer(tx, target)? {
            self.offer_head(sender, None)?;
        }
        Ok(())
    }

    fn offer_head(&mut self, sender: Sender, arbitrating: Option<u64>) -> Result<(), String> {
        while let Some((tx, target, retry)) = self.target_senders[&sender].candidate() {
            if self.suspended.contains(&tx) {
                return Ok(());
            }
            let checked = target.and_then(|base| {
                self.check_target_access(base, &self.transactions[&tx].record.request)?;
                Ok(base)
            });
            match checked {
                Ok(base) => {
                    self.routes.get_mut(&base).unwrap().ready.push_back(sender);
                    if Some(base) != arbitrating {
                        self.schedule_arbitration(base)?;
                    }
                    return Ok(());
                }
                Err(fault) => {
                    self.record_direct_acceptance(tx, target.is_ok());
                    self.accept_fault(tx, fault, retry)?;
                    self.target_senders.get_mut(&sender).unwrap().decide(true);
                }
            }
        }
        self.target_senders.remove(&sender);
        Ok(())
    }

    pub(super) fn withdraw_target(&mut self, port: SourceId, tx: usize) -> Result<(), String> {
        let sender = Sender::Port(port);
        let Some(output) = self.target_senders.get_mut(&sender) else {
            return Ok(());
        };
        let head = output.head();
        output.withdraw(tx);
        if let Some((id, target)) = head
            && tx == id
        {
            if let Ok(base) = target {
                let route = self.routes.get_mut(&base).unwrap();
                route.waiting.retain(|&p| p != sender);
                route.ready.retain(|&p| p != sender);
            }
            if let Some(next) = output.schedule() {
                self.queue.schedule_phase(
                    self.retry_edge(next)?,
                    self.target_phase,
                    Event::ResumeTarget(sender, next),
                )?;
            } else {
                self.target_senders.remove(&sender);
            }
        }
        Ok(())
    }

    pub(super) fn resume_target(&mut self, sender: Sender, tx: usize) -> Result<(), String> {
        if self
            .target_senders
            .get_mut(&sender)
            .is_some_and(|port| port.resume(tx))
        {
            self.offer_head(sender, None)?;
        }
        Ok(())
    }

    fn notify_senders(&mut self, base: u64) -> Result<(), String> {
        let now = self.queue.now();
        while let Some(sender) = self.routes.get_mut(&base).unwrap().waiting.pop_front() {
            let tx = self
                .target_senders
                .get_mut(&sender)
                .unwrap()
                .schedule()
                .expect("waiting sender");
            let edge = self.retry_edge(tx)?;
            if edge > now {
                self.queue.schedule_phase(
                    edge,
                    self.target_phase,
                    Event::ResumeTarget(sender, tx),
                )?;
            } else {
                assert!(self.target_senders.get_mut(&sender).unwrap().resume(tx));
                self.routes.get_mut(&base).unwrap().ready.push_back(sender);
            }
        }
        self.schedule_arbitration(base)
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
        if !route.arbitrate_scheduled && !route.ready.is_empty() {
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
        let route = self.routes.get_mut(&base).unwrap();
        route.arbitrate_scheduled = false;
        let mut cursor = route.next_port;
        let mut deferred_completions = Vec::new();
        let mut wake_at: Option<Tick> = None;
        let mut retry_signaled = false;
        loop {
            let route = self.routes.get_mut(&base).unwrap();
            let Some(index) = route
                .ready
                .iter()
                .enumerate()
                .min_by_key(|(_, sender)| match sender {
                    Sender::Port(port) if self.network.hops.is_empty() => {
                        let rank = self.ports.rank(*port);
                        (rank < cursor, rank)
                    }
                    _ => (false, 0),
                })
                .map(|(index, _)| index)
            else {
                break;
            };
            let sender = route.ready.remove(index).unwrap();
            let output = &self.target_senders[&sender];
            let (tx, _, retry) = output.candidate().expect("ready sender");
            if self.suspended.contains(&tx) {
                continue;
            }
            let record = &mut self.transactions.get_mut(&tx).unwrap().record;
            if retry {
                route.stats.retries += 1;
                if self.network.enters_direct_router(record.request.source) {
                    self.direct_stats.retries += 1;
                }
            }
            let request = &record.request;
            let rank = self.ports.rank(request.source);
            let offset = (request.address.0 - base) as usize;
            let id = TargetRequestId(tx as u64);
            let mut ctx = TargetContext::new(Tick(at));
            let packet = Packet {
                id,
                offset,
                request,
                depth: self.transfers.get(&tx).map_or(0, |t| t.path.len()),
                retry,
            };
            let outcome = route.target.try_packet(packet, &mut ctx)?;
            if let Some(next) = ctx.next_wake {
                wake_at = Some(match wake_at {
                    Some(current) => current.min(next),
                    None => next,
                });
            }
            retry_signaled |= ctx.retry_ready;
            match outcome {
                TargetSend::Accepted => {
                    self.record_admission(tx, TargetSend::Accepted, retry);
                    self.accept_target(tx, base, id, at)?;
                    deferred_completions.extend(ctx.completions);
                    cursor = (rank + 1) % self.ports.ids().len();
                }
                TargetSend::Rejected => {
                    if !ctx.completions.is_empty() {
                        return Err("target emitted completion for a rejected request".into());
                    }
                    route.stats.rejected += 1;
                    if self.network.enters_direct_router(request.source) {
                        self.direct_stats.rejected += 1;
                    }
                    route.waiting.push_back(sender);
                    self.target_senders.get_mut(&sender).unwrap().decide(false);
                    self.record_admission(tx, TargetSend::Rejected, retry);
                    continue;
                }
                TargetSend::Fault(fault) => {
                    if !ctx.completions.is_empty() {
                        return Err("target emitted completion for a faulted request".into());
                    }
                    self.accept_fault(tx, fault, retry)?;
                }
            }
            let output = self.target_senders.get_mut(&sender).unwrap();
            output.decide(true);
            self.offer_head(sender, Some(base))?;
            self.record_direct_acceptance(tx, true);
        }
        self.routes.get_mut(&base).unwrap().next_port = cursor;
        self.schedule_target_wake(base, wake_at, TargetPhase::Admission)?;
        for TargetCompletionEvent { id, completion } in deferred_completions {
            self.defer_target_completion(base, id, completion)?;
        }
        if retry_signaled {
            self.notify_senders(base)?;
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
        self.take_request_delay(tx);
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
            self.notify_senders(base)?;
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
        let Some(entry) = self.in_target.get(&id) else {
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
        let tx = entry.tx;
        let at = self.queue.now().0;
        let mut stats = self.routes[&base].stats.clone();
        stats.completed = stats
            .completed
            .checked_add(1)
            .ok_or("target completion counter overflow")?;
        stats.service_ticks = stats
            .service_ticks
            .checked_add(at - entry.accepted_at)
            .ok_or("target service tick counter overflow")?;
        stats.completion_latency_ticks = stats
            .completion_latency_ticks
            .checked_add(at - self.transactions[&tx].record.arrived_at)
            .ok_or("target latency counter overflow")?;
        let (mut result, mut exit) = match completion {
            TargetCompletion::Respond(result) => (result, None),
            TargetCompletion::Functional(service) => (service(&mut self.device_memory()?), None),
            TargetCompletion::Exit(code) => (ResponseResult::WriteAck, Some(code)),
        };
        let record = &self.transactions[&tx].record;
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
        self.in_target.remove(&id);
        self.routes.get_mut(&base).unwrap().stats = stats;
        if exit.is_some() {
            if self.exit_latched {
                exit = None;
                result = ResponseResult::Fault(Fault::ExitAlreadyRequested);
            } else {
                self.exit_latched = true;
            }
        }
        self.finish_completion(tx, result, exit)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_completion_preserves_target_ownership_and_counters() {
        let mut system = System::new(vec![0]).unwrap();
        system
            .mount(Route {
                base: 0,
                target: Target::FixedRam {
                    bandwidth: None,
                    issue_interval: Tick(0),
                    size_bytes: 16,
                    latency: 10,
                    capacity: 1,
                },
            })
            .unwrap();
        let tx = system
            .reserve(
                Request {
                    source: 0,
                    initiator: None,
                    id: 0,
                    address: PhysicalAddress(0),
                    operation: Operation::Read { size: 1 },
                    priority: 0,
                },
                0,
            )
            .unwrap();
        system.issue(tx).unwrap();
        let Some((Tick(0), Event::Arbitrate(base))) = system.queue.pop() else {
            panic!("expected target arbitration")
        };
        system.arbitrate(base).unwrap();
        assert_eq!(system.in_target.len(), 1);
        let id = *system.in_target.keys().next().unwrap();
        let error = system
            .complete_target(
                0,
                TargetRequestId(id.0 ^ 1),
                TargetCompletion::Functional(Box::new(|_| panic!("unexpected functional access"))),
            )
            .unwrap_err();
        assert!(error.contains("unknown completion"), "{error}");
        assert_eq!(system.queue.next_tick(), Some(Tick(10)));
        for (origin, reason) in [(16, "belonging to"), (0, "invalid target response")] {
            let error = system
                .complete_target(origin, id, TargetCompletion::Exit(1))
                .unwrap_err();
            assert!(error.contains(reason), "{error}");
            assert!(system.in_target.contains_key(&id));
            assert!(!system.exit_latched);
        }
        let Some((Tick(10), Event::TargetWake { base, phase })) = system.queue.pop() else {
            panic!("expected RAM completion")
        };
        let stats = &mut system.routes.get_mut(&base).unwrap().stats;
        assert_eq!(stats.accepted, 1);
        assert_eq!(stats.completed, 0);
        assert_eq!(stats.service_ticks, 0);
        assert_eq!(stats.completion_latency_ticks, 0);
        stats.completed = 1;
        stats.accepted = 2;
        stats.service_ticks = 5;
        stats.completion_latency_ticks = u64::MAX - 9;
        let error = system.target_wake(base, phase).unwrap_err();
        assert_eq!(error, "target latency counter overflow");
        let stats = &system.routes[&base].stats;
        assert_eq!(stats.completed, 1);
        assert_eq!(stats.service_ticks, 5);
        assert_eq!(stats.completion_latency_ticks, u64::MAX - 9);
        assert!(system.in_target.contains_key(&id));
        assert_eq!(system.transactions[&tx].record.completed_at, None);
    }
}
