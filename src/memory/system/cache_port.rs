use super::*;

pub(super) struct PortCache {
    pub(super) model: cache::Cache,
    pub(super) config: cache::Config,
    pub(super) name: String,
    pub(super) busy_since: Option<u64>,
    active: usize,
    transfers: BTreeMap<usize, usize>,
    stalled: VecDeque<usize>,
    offer_limit: usize,
    waiting: VecDeque<usize>,
}

impl PortCache {
    pub(super) fn withdraw(&mut self, tx: usize) {
        self.waiting.retain(|pending| *pending != tx);
    }
}

enum CacheEvent {
    Lookup(usize),
    Issue(usize),
    Install {
        child: usize,
        parent: usize,
        exit: Option<u64>,
    },
    Response(usize, Option<u64>),
}

impl From<CacheEvent> for Event {
    fn from(value: CacheEvent) -> Self {
        Event::Model(Box::new(value))
    }
}
impl ModelEvent for CacheEvent {
    fn deliver(self: Box<Self>, system: &mut System<'_>) -> Result<(), String> {
        match *self {
            Self::Lookup(tx) => system.cache_lookup(tx),
            Self::Install {
                child,
                parent,
                exit,
            } => system.finish_transfer(child, parent, exit),
            Self::Issue(tx) => system.issue(tx),
            Self::Response(tx, exit) => system.cache_response(tx, exit),
        }
    }
}

impl System<'_> {
    pub(crate) fn add_cache(
        &mut self,
        port: SourceId,
        name: String,
        config: cache::Config,
        offer_limit: usize,
    ) -> Result<(), String> {
        let model = cache::Cache::configured(&config)?;
        self.caches.insert(
            port,
            PortCache {
                model,
                config,
                name,
                busy_since: None,
                active: 0,
                transfers: BTreeMap::new(),
                stalled: VecDeque::new(),
                offer_limit,
                waiting: VecDeque::new(),
            },
        );
        Ok(())
    }

    pub(super) fn start_cache(&mut self, tx: usize, receiver: SourceId) -> Result<(), String> {
        let now = self.queue.now();
        let record = self.transactions.get_mut(&tx).unwrap();
        let cache = self.caches.get_mut(&receiver).unwrap();
        if self.trace {
            record.attempts.push(now);
        }
        if cache.active == cache.config.demand_slots {
            if cache.waiting.len() >= cache.offer_limit {
                return Err(format!("{} exceeded sender offer limit", cache.name));
            }
            cache.waiting.push_back(tx);
            cache.model.stats.rejected += 1;
            self.stats.rejected += 1;
            return Ok(());
        }
        self.cache_receivers.insert(tx, receiver);
        cache.busy_since.get_or_insert(now);
        cache.active += 1;
        cache.model.stats.accepted += 1;
        let latency = cache.config.lookup_latency;
        self.record_acceptance(tx, now);
        self.queue
            .schedule_after(latency, COMPLETE, CacheEvent::Lookup(tx).into())
    }

    fn cache_lookup(&mut self, tx: usize) -> Result<(), String> {
        let req = &self.transactions[&tx].request;
        let cache = self.caches.get_mut(&self.cache_receivers[&tx]).unwrap();
        let cfg = &cache.config;
        let cached = (cfg.start..cfg.start + cfg.size_bytes).contains(&req.address);
        let coverage = cfg.start..cfg.start + cfg.size_bytes;
        let crosses = |end: u64| {
            req.address < coverage.end
                && end >= coverage.start
                && !(cached && coverage.contains(&end))
        };
        let blocked_by_older = cache.stalled.iter().any(|older| {
            let previous = self.transactions[older].request.address;
            !coverage.contains(&previous)
                || !cached
                || previous / cfg.line_bytes as u64 == req.address / cfg.line_bytes as u64
        });
        let action = if blocked_by_older {
            cache::Action::Blocked
        } else if let Err(fault) = range_end(req.address, req.operation.size()) {
            cache::Action::Respond(ResponseResult::Fault(fault))
        } else if crosses(req.address + (req.operation.size() - 1) as u64) {
            cache::Action::Respond(ResponseResult::Fault(Fault::CrossesRoute))
        } else if cached
            && req.operation.size() > 0
            && !req.address.is_multiple_of(req.operation.size() as u64)
        {
            cache::Action::Respond(ResponseResult::Fault(Fault::Misaligned))
        } else {
            cache
                .model
                .lookup_for(tx, req.address, req.operation.clone(), cached)
        };
        let delay = if cached { 0 } else { cfg.bypass_latency };
        self.cache_action(tx, action, delay, None)
    }

    fn cache_action(
        &mut self,
        tx: usize,
        action: cache::Action,
        delay: u64,
        exit: Option<u64>,
    ) -> Result<(), String> {
        let port = self.cache_receivers[&tx];
        match action {
            cache::Action::Merged(leader) => {
                let primary = &self.transactions[&leader].request;
                let key = (primary.source, primary.id);
                self.transactions.get_mut(&tx).unwrap().merged_into = Some(key);
                Ok(())
            }
            cache::Action::Blocked => {
                self.caches.get_mut(&port).unwrap().stalled.push_back(tx);
                Ok(())
            }
            cache::Action::Send(address, operation) => {
                let child = self.next_tx;
                self.next_tx = child
                    .checked_add(1)
                    .ok_or("transaction sequence exhausted")?;
                let cache = self.caches.get_mut(&port).unwrap();
                cache.transfers.insert(child, tx);
                let now = self.queue.now();
                self.transactions.insert(
                    child,
                    Transaction {
                        merged_into: None,
                        parent_id: Some(self.transactions[&tx].request.id),
                        parent_source: Some(self.transactions[&tx].request.source),
                        request: Request {
                            source: port,
                            id: child as u64,
                            address,
                            operation,
                        },
                        arrived_at: now,
                        accepted_at: None,
                        completed_at: None,
                        withdrawn_at: None,
                        delivered_at: None,
                        delivery_order: None,
                        result: None,
                        attempts: vec![],
                        retries: vec![],
                    },
                );
                self.queue
                    .schedule_after(delay, SOURCE, CacheEvent::Issue(child).into())
            }
            cache::Action::Respond(result) => {
                self.transactions.get_mut(&tx).unwrap().result = Some(result);
                let latency = self.caches[&port]
                    .config
                    .response_latency
                    .checked_add(delay)
                    .ok_or("cache response time overflow")?;
                self.queue
                    .schedule_after(latency, RESPOND, CacheEvent::Response(tx, exit).into())
            }
        }
    }

    fn cache_response(&mut self, tx: usize, exit: Option<u64>) -> Result<(), String> {
        let now = self.queue.now();
        let record = self.transactions.get_mut(&tx).unwrap();
        record.completed_at = Some(now);
        if self.paths.contains_key(&tx) {
            self.return_response(tx, exit)
        } else {
            self.schedule_delivery(now, tx, exit)
        }
    }

    pub(super) fn release_cache(&mut self, port: SourceId) -> Result<(), String> {
        let now = self.queue.now();
        let cache = self.caches.get_mut(&port).unwrap();
        cache.model.stats.responses += 1;
        cache.active -= 1;
        if cache.active == 0 {
            cache.model.stats.occupied_ticks += now - cache.busy_since.take().unwrap();
        }
        let next = cache
            .waiting
            .iter()
            .position(|tx| {
                self.stopping.is_none()
                    || self.transactions[tx].accepted_at.is_some()
                    || self.transactions[tx].parent_id.is_some()
            })
            .and_then(|i| cache.waiting.remove(i));
        if let Some(next) = next {
            cache.model.stats.retries += 1;
            self.stats.retries += 1;
            if self.trace {
                self.transactions.get_mut(&next).unwrap().retries.push(now);
            }
            self.start_cache(next, port)?;
        }
        Ok(())
    }

    fn finish_transfer(
        &mut self,
        child: usize,
        parent: usize,
        exit: Option<u64>,
    ) -> Result<(), String> {
        let child_id = child;
        let mut child = self.transactions.remove(&child_id).unwrap();
        let port = child.request.source;
        let cache = self.caches.get_mut(&port).unwrap();
        cache.transfers.remove(&child_id);
        let demand = &self.transactions[&parent].request;
        let result = child.result.take().unwrap();
        if self.trace {
            child.result = Some(result.clone());
            self.completed_transfers.push(child);
        }
        let outcome = cache.model.complete_for(parent, result);
        let action = match outcome {
            Ok(action) => action,
            Err(error) => {
                self.failure = Some(RunFailure {
                    component: cache.name.clone(),
                    source: demand.source,
                    id: demand.id,
                    address: demand.address,
                    writeback_address: error.writeback_address,
                    message: error.message,
                });
                if self.stopping.is_none() {
                    self.stopping = Some(StopReason::SimulationError);
                }
                return Ok(());
            }
        };
        for (tx, action) in action {
            self.cache_action(tx, action, 0, exit)?;
        }
        let stalled = std::mem::take(&mut self.caches.get_mut(&port).unwrap().stalled);
        for tx in stalled {
            self.cache_lookup(tx)?;
        }
        Ok(())
    }

    pub(super) fn receive_transfer(
        &mut self,
        port: SourceId,
        tx: usize,
        exit: Option<u64>,
    ) -> Result<bool, String> {
        let Some(cache) = self.caches.get(&port) else {
            return Ok(false);
        };
        let parent = *cache
            .transfers
            .get(&tx)
            .ok_or_else(|| format!("{} received an unexpected response for {tx}", cache.name))?;
        let install = cache.model.waiting_for_fill(parent)
            && cache.config.install_latency > 0
            && matches!(
                self.transactions[&tx].result,
                Some(ResponseResult::ReadData(_))
            );
        let latency = cache.config.install_latency;
        self.transactions.get_mut(&tx).unwrap().delivered_at = Some(self.queue.now());
        if let Some(receiver) = self.cache_receivers.remove(&tx) {
            self.release_cache(receiver)?;
        }
        if install {
            self.queue.schedule_after(
                latency,
                COMPLETE,
                CacheEvent::Install {
                    child: tx,
                    parent,
                    exit,
                }
                .into(),
            )?;
            return Ok(true);
        }
        self.finish_transfer(tx, parent, exit)?;
        Ok(true)
    }
}
