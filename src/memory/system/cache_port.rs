//! Single-slot cache ports and their private timed events.
use super::*;

pub(super) struct PortCache {
    pub(super) model: cache::L1,
    pub(super) config: cache::Config,
    pub(super) name: String,
    pub(super) busy_since: Option<u64>,
    pub(super) transfer: Option<(usize, usize)>,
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
        let model = cache::L1::new(config.line_bytes, config.sets, config.read_only)?;
        self.caches.insert(
            port,
            PortCache {
                model,
                config,
                name,
                busy_since: None,
                transfer: None,
                offer_limit,
                waiting: VecDeque::new(),
            },
        );
        Ok(())
    }

    pub(super) fn start_cache(&mut self, tx: usize) -> Result<(), String> {
        let now = self.queue.now();
        let record = self.transactions.get_mut(&tx).unwrap();
        let cache = self.caches.get_mut(&record.request.source).unwrap();
        if self.trace {
            record.attempts.push(now);
        }
        if cache.busy_since.is_some() {
            if cache.waiting.len().saturating_add(1) >= cache.offer_limit {
                return Err(format!("{} exceeded sender offer limit", cache.name));
            }
            cache.waiting.push_back(tx);
            cache.model.stats.rejected += 1;
            self.stats.rejected += 1;
            return Ok(());
        }
        cache.busy_since = Some(now);
        cache.model.stats.accepted += 1;
        self.stats.accept(&record.request.operation);
        record.accepted_at = Some(now);
        self.in_flight += 1;
        self.queue.schedule_after(
            cache.config.lookup_latency,
            COMPLETE,
            CacheEvent::Lookup(tx).into(),
        )
    }

    fn cache_lookup(&mut self, tx: usize) -> Result<(), String> {
        let req = &self.transactions[&tx].request;
        let cache = self.caches.get_mut(&req.source).unwrap();
        let cfg = &cache.config;
        let cached = (cfg.start..cfg.start + cfg.size_bytes).contains(&req.address);
        let coverage = cfg.start..cfg.start + cfg.size_bytes;
        let crosses = |end: u64| {
            req.address < coverage.end
                && end >= coverage.start
                && !(cached && coverage.contains(&end))
        };
        let action = if let Err(fault) = range_end(req.address, req.operation.size()) {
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
                .lookup(req.address, req.operation.clone(), cached)?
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
        let port = self.transactions[&tx].request.source;
        match action {
            cache::Action::Send(address, operation) => {
                let child = self.next_tx;
                self.next_tx = child
                    .checked_add(1)
                    .ok_or("transaction sequence exhausted")?;
                let cache = self.caches.get_mut(&port).unwrap();
                if cache.transfer.replace((child, tx)).is_some() {
                    return Err(format!(
                        "{} issued overlapping downstream transfers",
                        cache.name
                    ));
                }
                let now = self.queue.now();
                self.transactions.insert(
                    child,
                    Transaction {
                        parent_id: Some(self.transactions[&tx].request.id),
                        request: Request {
                            source: port,
                            id: child as u64,
                            address,
                            operation,
                        },
                        arrived_at: now,
                        accepted_at: Some(now),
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
                    .ok_or("L1 response time overflow")?;
                self.queue
                    .schedule_after(latency, RESPOND, CacheEvent::Response(tx, exit).into())
            }
        }
    }

    fn cache_response(&mut self, tx: usize, exit: Option<u64>) -> Result<(), String> {
        let now = self.queue.now();
        let record = self.transactions.get_mut(&tx).unwrap();
        record.completed_at = Some(now);
        self.schedule_delivery(now, tx, exit)
    }

    pub(super) fn release_cache(&mut self, port: SourceId, accepted_at: u64) -> Result<(), String> {
        let now = self.queue.now();
        let cache = self.caches.get_mut(&port).unwrap();
        cache.model.stats.responses += 1;
        cache.model.stats.occupied_ticks += now - accepted_at;
        cache.busy_since = None;
        if self.stopping.is_none()
            && let Some(next) = cache.waiting.pop_front()
        {
            cache.model.stats.retries += 1;
            self.stats.retries += 1;
            if self.trace {
                self.transactions.get_mut(&next).unwrap().retries.push(now);
            }
            self.start_cache(next)?;
        }
        Ok(())
    }

    fn finish_transfer(
        &mut self,
        child: usize,
        parent: usize,
        exit: Option<u64>,
    ) -> Result<(), String> {
        let child = self.transactions.remove(&child).unwrap();
        let cache = self.caches.get_mut(&child.request.source).unwrap();
        cache.transfer = None;
        let demand = &self.transactions[&parent].request;
        let action = match cache.model.complete(child.result.unwrap()) {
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
        self.cache_action(parent, action, 0, exit)
    }

    pub(super) fn receive_transfer(
        &mut self,
        port: SourceId,
        tx: usize,
        exit: Option<u64>,
    ) -> Result<bool, String> {
        if let Some(cache) = self.caches.get_mut(&port)
            && let Some((child_id, parent)) = cache.transfer
            && tx == child_id
        {
            if cache.model.waiting_for_fill()
                && cache.config.install_latency > 0
                && matches!(
                    self.transactions[&tx].result,
                    Some(ResponseResult::ReadData(_))
                )
            {
                self.queue.schedule_after(
                    cache.config.install_latency,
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
            return Ok(true);
        }
        Ok(false)
    }
}
