use super::*;

pub(super) struct PortCache {
    pub(super) model: cache::Cache,
    pub(super) config: cache::Config,
    pub(super) name: String,
    pub(super) busy_since: Option<u64>,
    tags: cache::arrays::Array,
    data: cache::arrays::Array,
    active: usize,
    transfers: BTreeMap<usize, Option<usize>>,
    stalled: VecDeque<usize>,
    lookup_order: VecDeque<usize>,
    offer_limit: usize,
    waiting: VecDeque<usize>,
}

#[derive(serde::Serialize, serde::Deserialize)]
pub(super) struct PortState {
    model: cache::CacheState,
    tags: cache::arrays::Array,
    data: cache::arrays::Array,
}

impl PortCache {
    pub(super) fn save(&self) -> Result<PortState, String> {
        if self.active != 0
            || self.busy_since.is_some()
            || !self.transfers.is_empty()
            || !self.stalled.is_empty()
            || !self.lookup_order.is_empty()
            || !self.waiting.is_empty()
        {
            return Err(format!("cache {} is not drained", self.name));
        }
        Ok(PortState {
            model: self.model.save()?,
            tags: self.tags.clone(),
            data: self.data.clone(),
        })
    }

    pub(super) fn restore(&mut self, state: PortState) -> Result<(), String> {
        self.tags.restore(state.tags)?;
        self.data.restore(state.data)?;
        self.model.restore(
            state.model,
            self.config.start..self.config.start + self.config.size_bytes,
        )
    }

    pub(super) fn tag_ready(&mut self, now: u64, retry: bool) -> Result<u64, String> {
        let at = self.tags.reserve(
            now,
            if retry && self.config.tag_ports.is_none() {
                0
            } else {
                self.config.lookup_latency
            },
        )?;
        self.model.stats.tag_accesses = self.tags.accesses;
        self.model.stats.tag_wait_ticks = self.tags.wait_ticks;
        Ok(at)
    }

    pub(super) fn data_ready(&mut self, now: u64) -> Result<u64, String> {
        let at = self.data.reserve(now, self.config.data_latency)?;
        self.model.stats.data_accesses = self.data.accesses;
        self.model.stats.data_wait_ticks = self.data.wait_ticks;
        Ok(at)
    }

    pub(super) fn withdraw(&mut self, tx: usize) {
        self.waiting.retain(|pending| *pending != tx);
    }
}

pub(super) enum CacheEvent {
    Lookup(usize),
    Prefetch(usize),
    Access(usize),
    Issue(usize),
    Install {
        child: usize,
        parent: Option<usize>,
        exit: Option<u64>,
    },
    Response(usize, Option<u64>),
}

impl From<CacheEvent> for Event {
    fn from(value: CacheEvent) -> Self {
        Event::Model(ModelEvent::Cache(value))
    }
}
impl CacheEvent {
    pub(super) fn deliver(self, system: &mut System<'_>) -> Result<(), String> {
        match self {
            Self::Lookup(tx) => system.cache_lookup(tx),
            Self::Prefetch(tx) => {
                let req = &system.transactions[&tx].record.request;
                let port = req.source;
                let cache = system.caches.get_mut(&port).unwrap();
                if system.stopping.is_none() && cache.model.reserve_prefetch(tx, req.address.0) {
                    cache.transfers.insert(tx, None);
                    system
                        .queue
                        .schedule(system.queue.now(), SOURCE, Self::Issue(tx).into())
                } else {
                    let request = system.transactions.remove(&tx).unwrap().record.request;
                    system.finish_live(port, request.id);
                    Ok(())
                }
            }
            Self::Access(tx) => system.cache_access(tx),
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
        let model = cache::Cache::configured(&config, self.storage.clone())?;
        self.caches.insert(
            port,
            PortCache {
                tags: cache::arrays::Array::new(config.tag_ports)?,
                data: cache::arrays::Array::new(config.data_ports)?,
                model,
                config,
                name,
                busy_since: None,
                active: 0,
                transfers: BTreeMap::new(),
                stalled: VecDeque::new(),
                lookup_order: VecDeque::new(),
                offer_limit,
                waiting: VecDeque::new(),
            },
        );
        Ok(())
    }

    pub(super) fn start_cache(&mut self, tx: usize, receiver: SourceId) -> Result<(), String> {
        let now = self.queue.now().0;
        let tracked = self.transactions.get_mut(&tx).unwrap();
        let record = &mut tracked.record;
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
        tracked.cache_receiver = Some(receiver);
        cache.busy_since.get_or_insert(now);
        cache.active += 1;
        cache.lookup_order.push_back(tx);
        cache.model.stats.accepted += 1;
        let at = if (cache.config.start..cache.config.start + cache.config.size_bytes)
            .contains(&record.request.address.0)
        {
            cache.tag_ready(now, false)?
        } else {
            now.checked_add(cache.config.lookup_latency)
                .ok_or("cache lookup time overflow")?
        };
        self.record_acceptance(tx, now);
        self.queue
            .schedule(Tick(at), COMPLETE, CacheEvent::Lookup(tx).into())
    }

    fn cache_lookup(&mut self, tx: usize) -> Result<(), String> {
        let tracked = &self.transactions[&tx];
        let req = &tracked.record.request;
        let port = tracked.cache_receiver.expect("cache lookup");
        let cache = self.caches.get_mut(&port).unwrap();
        let cfg = &cache.config;
        let cached = (cfg.start..cfg.start + cfg.size_bytes).contains(&req.address.0);
        let coverage = cfg.start..cfg.start + cfg.size_bytes;
        let crosses = |end: u64| {
            req.address.0 < coverage.end
                && end >= coverage.start
                && !(cached && coverage.contains(&end))
        };
        let blocked_by_older = cache
            .lookup_order
            .iter()
            .take_while(|&&older| older != tx)
            .any(|older| {
                let previous = self.transactions[older].record.request.address;
                !coverage.contains(&previous.0)
                    || !cached
                    || previous.0 / cfg.line_bytes as u64 == req.address.0 / cfg.line_bytes as u64
            });
        let action = if blocked_by_older {
            cache::Action::Blocked
        } else if let Err(fault) = range_end(req.address.0, req.operation.size()) {
            cache::Action::Respond(ResponseResult::Fault(fault))
        } else if crosses(req.address.0 + (req.operation.size() - 1) as u64) {
            cache::Action::Respond(ResponseResult::Fault(Fault::CrossesRoute))
        } else {
            cache.model.lookup_for(
                tx,
                req.initiator,
                req.address.0,
                req.operation.clone(),
                cached,
            )
        };
        let delay = if cached { 0 } else { cfg.bypass_latency };
        let progress = action != cache::Action::Blocked;
        if progress {
            cache.lookup_order.retain(|pending| *pending != tx);
        }
        let candidate = if cfg.next_line_prefetch
            && cached
            && matches!(action, cache::Action::Send(..))
            && matches!(
                req.operation,
                Operation::Read { .. } | Operation::Fetch { .. }
            )
            && self.stopping.is_none()
            && self.instruction_sync.is_none()
            && self.live.get(&port).is_none_or(BTreeMap::is_empty)
        {
            let bytes = cfg.line_bytes as u64;
            let base = req.address.0 & !(bytes - 1);
            base.checked_add(bytes)
                .filter(|next| coverage.contains(next) && next >> 12 == base >> 12)
                .map(|next| (next, cfg.line_bytes, req.source, req.id))
        } else {
            None
        };
        self.cache_action(port, tx, action, delay, None)?;
        if let Some((address, size, source, id)) = candidate
            && self
                .route(address, size)
                .is_ok_and(|base| self.routes[&base].kind == MemoryKind::Ram)
        {
            let now = self.queue.now().0;
            let at = self.caches.get_mut(&port).unwrap().tag_ready(now, false)?;
            let tx = self.reserve(
                Request {
                    source: port,
                    initiator: None,
                    id: self.next_tx as u64,
                    address: crate::address::PhysicalAddress(address),
                    operation: Operation::Read { size },
                },
                now,
            )?;
            let record = &mut self.transactions.get_mut(&tx).unwrap().record;
            record.parent_source = Some(source);
            record.parent_id = Some(id);
            self.in_flight += 1;
            self.queue
                .schedule(Tick(at), COMPLETE, CacheEvent::Prefetch(tx).into())?;
        }
        if progress {
            self.retry_cache(port)
        } else {
            Ok(())
        }
    }

    fn cache_action(
        &mut self,
        port: SourceId,
        tx: usize,
        action: cache::Action,
        delay: u64,
        exit: Option<u64>,
    ) -> Result<(), String> {
        match action {
            cache::Action::Access => {
                let now = self.queue.now().0;
                let cache = self.caches.get_mut(&port).unwrap();
                let at = cache.data_ready(now)?;
                if at == now {
                    let action = cache.model.complete_access(tx);
                    return self.cache_action(port, tx, action, 0, exit);
                }
                self.queue
                    .schedule(Tick(at), COMPLETE, CacheEvent::Access(tx).into())
            }
            cache::Action::Merged(leader) => {
                let primary = &self.transactions[&leader].record.request;
                let key = (primary.source, primary.id);
                self.transactions.get_mut(&tx).unwrap().record.merged_into = Some(key);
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
                cache.transfers.insert(child, Some(tx));
                let parent = &self.transactions[&tx].record.request;
                let initiator = if cache.model.bypass == Some(tx) {
                    parent.initiator
                } else {
                    None
                };
                let now = self.queue.now().0;
                let ready = if cache.model.writing_back(tx) {
                    cache.data_ready(now)?
                } else {
                    now
                };
                let issue_at = ready
                    .checked_add(delay)
                    .ok_or("cache issue tick overflow")?;
                self.transactions.insert(
                    child,
                    TrackedTransaction::new(
                        Request {
                            source: port,
                            initiator,
                            id: child as u64,
                            address: crate::address::PhysicalAddress(address),
                            operation,
                        },
                        now,
                        Some(parent),
                    ),
                );
                self.queue
                    .schedule(Tick(issue_at), SOURCE, CacheEvent::Issue(child).into())
            }
            cache::Action::Respond(result) => {
                self.transactions.get_mut(&tx).unwrap().record.result = Some(result);
                let latency = self.caches[&port]
                    .config
                    .response_latency
                    .checked_add(delay)
                    .ok_or("cache response time overflow")?;
                self.queue.schedule_after(
                    Tick(latency),
                    RESPOND,
                    CacheEvent::Response(tx, exit).into(),
                )
            }
        }
    }

    fn cache_response(&mut self, tx: usize, exit: Option<u64>) -> Result<(), String> {
        let now = self.queue.now().0;
        let record = &mut self.transactions.get_mut(&tx).unwrap().record;
        record.completed_at = Some(now);
        if self.paths.contains_key(&tx) {
            self.return_response(tx, exit)
        } else {
            self.schedule_delivery(now, tx, exit)
        }
    }

    pub(super) fn release_cache(&mut self, port: SourceId) -> Result<(), String> {
        let now = self.queue.now().0;
        let cache = self.caches.get_mut(&port).unwrap();
        cache.model.stats.responses += 1;
        cache.active -= 1;
        if cache.active == 0 {
            cache.model.stats.occupied_ticks += now - cache.busy_since.take().unwrap();
        }
        if let Some(next) = cache.waiting.pop_front() {
            cache.model.stats.retries += 1;
            self.stats.retries += 1;
            if self.trace {
                self.transactions
                    .get_mut(&next)
                    .unwrap()
                    .record
                    .retries
                    .push(now);
            }
            self.start_cache(next, port)?;
        }
        Ok(())
    }

    fn finish_transfer(
        &mut self,
        child: usize,
        parent: Option<usize>,
        exit: Option<u64>,
    ) -> Result<(), String> {
        let child_id = child;
        let mut child = self.transactions.remove(&child_id).unwrap().record;
        let port = child.request.source;
        if parent.is_none() {
            self.finish_live(port, child.request.id);
        }
        let cache = self.caches.get_mut(&port).unwrap();
        cache.transfers.remove(&child_id);
        let demand = parent.map_or(&child.request, |id| &self.transactions[&id].record.request);
        let (source, id, address) = (demand.source, demand.id, demand.address.0);
        let result = child.result.take().unwrap();
        if self.trace {
            child.result = Some(result.clone());
            self.completed_transfers.push(child);
        }
        let outcome = cache.model.complete_for(parent.unwrap_or(child_id), result);
        let action = match outcome {
            Ok(action) => action,
            Err(error) => {
                self.failure = Some(RunFailure {
                    component: cache.name.clone(),
                    source,
                    id,
                    address,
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
            self.cache_action(port, tx, action, 0, exit)?;
        }
        self.retry_cache(port)
    }

    fn cache_access(&mut self, tx: usize) -> Result<(), String> {
        let port = self.transactions[&tx].cache_receiver.expect("cache access");
        let action = self
            .caches
            .get_mut(&port)
            .unwrap()
            .model
            .complete_access(tx);
        self.cache_action(port, tx, action, 0, None)?;
        self.retry_cache(port)
    }

    fn retry_cache(&mut self, port: SourceId) -> Result<(), String> {
        let stalled = std::mem::take(&mut self.caches.get_mut(&port).unwrap().stalled);
        for tx in stalled {
            let cache = self.caches.get_mut(&port).unwrap();
            let now = self.queue.now().0;
            let address = self.transactions[&tx].record.request.address;
            let at = if (cache.config.start..cache.config.start + cache.config.size_bytes)
                .contains(&address.0)
            {
                cache.tag_ready(now, true)?
            } else {
                now
            };
            if at > now {
                self.queue
                    .schedule(Tick(at), COMPLETE, CacheEvent::Lookup(tx).into())?;
            } else {
                self.cache_lookup(tx)?;
            }
        }
        Ok(())
    }

    pub(super) fn receive_transfer(
        &mut self,
        port: SourceId,
        tx: usize,
        exit: Option<u64>,
    ) -> Result<bool, String> {
        let Some(cache) = self.caches.get_mut(&port) else {
            return Ok(false);
        };
        let parent = *cache
            .transfers
            .get(&tx)
            .ok_or_else(|| format!("{} received an unexpected response for {tx}", cache.name))?;
        let install = cache.model.waiting_for_fill(parent.unwrap_or(tx))
            && matches!(
                self.transactions[&tx].record.result,
                Some(ResponseResult::ReadData(_))
            );
        let ready = if install {
            cache
                .data_ready(self.queue.now().0)?
                .checked_add(cache.config.install_latency)
                .ok_or("cache install tick overflow")?
        } else {
            self.queue.now().0
        };
        let tracked = self.transactions.get_mut(&tx).unwrap();
        tracked.record.delivered_at = Some(self.queue.now().0);
        if let Some(receiver) = tracked.cache_receiver.take() {
            self.release_cache(receiver)?;
        }
        if ready > self.queue.now().0 {
            self.queue.schedule(
                Tick(ready),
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
