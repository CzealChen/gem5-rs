use super::*;

impl System<'_> {
    pub(super) fn discard_obsolete_requests(&mut self) {
        self.queue.discard_while(|event| {
            let tx = match event {
                Event::Settle(tx, _)
                | Event::Arrival(tx)
                | Event::ResumeHop(_, tx)
                | Event::ResumeTarget(_, tx)
                | Event::Model(ModelEvent::Cache(cache_port::CacheEvent::Resume(_, tx))) => tx,
                _ => return false,
            };
            self.transactions
                .get(tx)
                .is_none_or(|tracked| tracked.record.withdrawn_at.is_some())
        });
    }

    pub(super) fn send_request(
        &mut self,
        id: SourceId,
        at: u64,
        tx: u64,
        address: PhysicalAddress,
        operation: Operation,
    ) -> Result<(), String> {
        let index = self.sources[&id].as_source().output(&operation);
        let port = self
            .ports
            .resolve(id, index)
            .ok_or_else(|| format!("unbound output {id}.{index}"))?;
        let priority = self.sources[&id].as_source().priority();
        let tx = self.reserve(
            Request {
                source: port,
                initiator: Some(id),
                id: tx,
                address,
                operation,
                priority,
            },
            at,
        )?;
        self.schedule_arrival(tx, at)
    }

    pub(super) fn schedule_arrival(&mut self, tx: usize, at: u64) -> Result<(), String> {
        self.queue.schedule(Tick(at), SOURCE, Event::Arrival(tx))?;
        self.record_submission(tx);
        self.pending_arrivals.insert(tx, None);
        Ok(())
    }

    pub(super) fn buffered_request(&self, port: SourceId, id: u64) -> bool {
        let owner = self.ports.owner(port);
        self.sources
            .get(&owner)
            .and_then(|s| s.as_cpu())
            .is_some_and(|s| s.is_buffered_write(id))
    }

    pub(super) fn reserve(&mut self, request: Request, at: u64) -> Result<usize, String> {
        let port = request.source;
        let live = self.live.get(&port);
        if live.is_some_and(|live| live.contains_key(&request.id)) {
            return Err(format!(
                "source {} reused in-flight transaction ID {}",
                port, request.id
            ));
        }
        let capacity = self.ports.window(port).get();
        if live.map_or(0, BTreeMap::len) >= capacity {
            return Err(format!(
                "source {port} exceeded its request window of {capacity}"
            ));
        }
        let tx = self.next_tx;
        self.next_tx = tx.checked_add(1).ok_or("transaction sequence exhausted")?;
        self.live.entry(port).or_default().insert(request.id, tx);
        self.transactions
            .insert(tx, TrackedTransaction::new(request, at, None));
        Ok(tx)
    }

    pub(super) fn arrive(&mut self, tx: usize) -> Result<(), String> {
        let Some(settle) = self.pending_arrivals.remove(&tx) else {
            return Ok(());
        };
        if self.suspended.contains(&tx) {
            return Ok(());
        }
        let port = self.transactions[&tx].record.request.source;
        self.issue(tx)?;
        if let Some(due) = settle {
            let phase = match self.network.entries.get(&port) {
                Some(Receiver::Router(input)) => self.hop_phase(input.hop),
                Some(Receiver::Cache(_)) => usize::from(ARBITRATE),
                _ => self.target_phase,
            };
            self.queue
                .schedule_phase(self.queue.now(), phase, Event::Settle(tx, due))?;
        }
        Ok(())
    }

    pub(super) fn invalidate(
        &mut self,
        owner: SourceId,
        request: u64,
        due: Tick,
    ) -> Result<(), String> {
        let port = self.withdrawal_port(owner, request)?;
        let tx = self.live[&port][&request];
        if let Some(settle) = self.pending_arrivals.get_mut(&tx)
            && self.transactions[&tx].record.arrived_at == self.queue.now().0
        {
            *settle = Some(due);
            Ok(())
        } else {
            self.settle(tx, due)
        }
    }

    pub(super) fn settle(&mut self, tx: usize, due: Tick) -> Result<(), String> {
        let Some(tracked) = self.transactions.get_mut(&tx) else {
            return Ok(());
        };
        let record = &tracked.record;
        if record.accepted_at.is_some() && !tracked.invalidated {
            tracked.invalidated = true;
            self.traffic
                .get_mut(&record.request.source)
                .unwrap()
                .port
                .invalidated += 1;
        }
        if record.withdrawn_at.is_some() || record.accepted_at.is_some() {
            return Ok(());
        }
        if due > self.queue.now() {
            if self.suspended.insert(tx) {
                self.queue.schedule(due, SOURCE, Event::Settle(tx, due))?;
            }
            return Ok(());
        }
        let (port, id) = (record.request.source, record.request.id);
        self.withdraw(port, id)
    }

    pub(super) fn cancel_pending(&mut self, owner: SourceId) -> Result<(), String> {
        let pending: Vec<_> = self
            .ports
            .outputs(owner)
            .flat_map(|port| {
                self.live
                    .get(&port)
                    .into_iter()
                    .flatten()
                    .map(move |(&id, &tx)| (port, id, tx))
            })
            .filter(|&(_, _, tx)| self.transactions[&tx].record.accepted_at.is_none())
            .collect();
        for (port, id, _) in pending {
            self.withdraw(port, id)?;
        }
        Ok(())
    }

    fn withdrawal_port(&self, owner: SourceId, id: u64) -> Result<SourceId, String> {
        let mut matches = self.ports.outputs(owner).filter(|port| {
            self.live
                .get(port)
                .is_some_and(|requests| requests.contains_key(&id))
        });
        let port = matches.next().ok_or("withdrawal requires a live request")?;
        if matches.next().is_some() {
            return Err(format!(
                "ambiguous withdrawal for source {owner} request {id}"
            ));
        }
        Ok(port)
    }

    pub(super) fn withdraw(&mut self, port: SourceId, id: u64) -> Result<(), String> {
        let tx = *self
            .live
            .get(&port)
            .and_then(|requests| requests.get(&id))
            .ok_or("withdrawal requires a live request")?;
        let record = &mut self.transactions.get_mut(&tx).unwrap().record;
        if record.accepted_at.is_some() {
            return Err("cannot withdraw an accepted request".into());
        }
        let at = self.queue.now();
        record.withdrawn_at = Some(at.0);
        self.traffic.get_mut(&port).unwrap().port.withdrawn += 1;
        self.suspended.remove(&tx);
        self.live.get_mut(&port).unwrap().remove(&id);
        self.pending_arrivals.remove(&tx);
        match self.network.entries.get(&port).copied() {
            Some(Receiver::Router(input)) => {
                if self.arbiters[input.hop].withdraw(input.rank, tx) {
                    self.schedule_hop(input.hop)?;
                }
            }
            Some(Receiver::Cache(receiver)) => {
                if self.cache_senders.get_mut(&receiver).unwrap().withdraw(tx) {
                    self.wake_cache_sender(receiver)?;
                }
            }
            _ => self.withdraw_target(port, tx)?,
        }
        if !self.trace {
            self.transactions.remove(&tx);
        }
        let owner = self.ports.owner(port);
        self.sources
            .get_mut(&owner)
            .expect("registered source")
            .as_source_mut()
            .on_withdraw(at, id);
        Ok(())
    }
}
