use super::*;

#[derive(Clone, Copy)]
enum Transfer {
    Demand(usize),
    Prefetch,
    Writeback { demand_address: u64 },
}

enum Wait {
    Order,
    Resource(cache::Stall),
}

pub(super) enum TagAccess {
    Lookup,
    Retry,
    Scan,
}

pub(super) struct PortCache {
    pub(super) model: cache::Cache,
    pub(super) config: cache::Config,
    pub(super) name: String,
    pub(super) busy_since: Option<u64>,
    tags: cache::arrays::Array,
    data: cache::arrays::Array,
    active: usize,
    queued_accesses: usize,
    transfers: BTreeMap<usize, Transfer>,
    stalled: VecDeque<(usize, Wait)>,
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
        self.model.restore(state.model, self.config.coverage())
    }

    pub(super) fn tag_ready(&mut self, now: u64, access: TagAccess) -> Result<u64, String> {
        let latency = self.config.lookup_latency;
        let at = match access {
            TagAccess::Scan => {
                self.tags
                    .reserve_scan(now, latency, self.config.sets * self.config.ways)
            }
            TagAccess::Retry if self.config.tag_ports.is_none() => self.tags.reserve(now, 0),
            _ => self.tags.reserve(now, latency),
        };
        self.model.stats.tag_accesses = self.tags.accesses;
        self.model.stats.tag_wait_ticks = self.tags.wait_ticks;
        at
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
    Install { child: usize, exit: Option<u64> },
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
                let allowed = system.prefetch_allowed();
                let req = &system.transactions[&tx].record.request;
                let port = req.source;
                let cache = system.caches.get_mut(&port).unwrap();
                if allowed && cache.model.reserve_prefetch(tx, req.address.0) {
                    system
                        .queue
                        .schedule(system.queue.now(), SOURCE, Self::Issue(tx).into())
                } else {
                    cache.transfers.remove(&tx);
                    let request = system.transactions.remove(&tx).unwrap().record.request;
                    system.finish_live(port, request.id);
                    Ok(())
                }
            }
            Self::Access(tx) => system.cache_access(tx),
            Self::Install { child, exit } => system.finish_transfer(child, exit),
            Self::Issue(tx) => system.issue(tx),
            Self::Response(tx, exit) => system.cache_response(tx, exit),
        }
    }
}

impl System<'_> {
    fn prefetch_allowed(&self) -> bool {
        self.stopping.is_none() && self.instruction_sync.is_none()
    }

    pub(crate) fn add_cache(
        &mut self,
        port: SourceId,
        name: String,
        config: cache::Config,
        offer_limit: usize,
    ) -> Result<(), String> {
        let model = cache::Cache::configured(&config, self.storage.clone())?;
        self.set_request_window(port, config.background_window()?)?;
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
                queued_accesses: 0,
                transfers: BTreeMap::new(),
                stalled: VecDeque::new(),
                lookup_order: VecDeque::new(),
                offer_limit,
                waiting: VecDeque::new(),
            },
        );
        Ok(())
    }

    pub(super) fn start_cache(
        &mut self,
        tx: usize,
        receiver: SourceId,
        retry: bool,
    ) -> Result<(), String> {
        let now = self.queue.now().0;
        let tracked = self.transactions.get_mut(&tx).unwrap();
        let record = &mut tracked.record;
        let cache = self.caches.get_mut(&receiver).unwrap();
        if self.trace {
            record.record_attempt(now, retry);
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
        let at = if cache.config.coverage().contains(&record.request.address.0) {
            cache.tag_ready(now, TagAccess::Lookup)?
        } else {
            now.checked_add(cache.config.lookup_latency)
                .ok_or("cache lookup time overflow")?
        };
        self.queue
            .schedule(Tick(at), COMPLETE, CacheEvent::Lookup(tx).into())?;
        tracked.cache_receiver = Some(receiver);
        cache.busy_since.get_or_insert(now);
        cache.active += 1;
        cache.lookup_order.push_back(tx);
        cache.model.stats.accepted += 1;
        self.record_acceptance(tx, now);
        Ok(())
    }

    fn blocked_by_older(&self, port: SourceId, tx: usize) -> bool {
        let cache = &self.caches[&port];
        let cfg = &cache.config;
        let coverage = cfg.coverage();
        let req = &self.transactions[&tx].record.request;
        let cached = coverage.contains(&req.address.0);
        cache
            .lookup_order
            .iter()
            .take_while(|&&older| older != tx)
            .any(|older| {
                let previous = self.transactions[older].record.request.address;
                !coverage.contains(&previous.0)
                    || !cached
                    || previous.0 / cfg.line_bytes as u64 == req.address.0 / cfg.line_bytes as u64
            })
    }

    fn cache_lookup(&mut self, tx: usize) -> Result<(), String> {
        let prefetch_allowed = self.prefetch_allowed();
        let tracked = &self.transactions[&tx];
        let req = &tracked.record.request;
        let port = tracked.cache_receiver.expect("cache lookup");
        if self.blocked_by_older(port, tx) {
            self.caches
                .get_mut(&port)
                .unwrap()
                .stalled
                .push_back((tx, Wait::Order));
            return Ok(());
        }
        let cache = self.caches.get_mut(&port).unwrap();
        let cfg = &cache.config;
        let coverage = cfg.coverage();
        let cached = coverage.contains(&req.address.0);
        let crosses = |end: u64| {
            req.address.0 < coverage.end
                && end >= coverage.start
                && !(cached && coverage.contains(&end))
        };
        let action = if let Err(fault) = range_end(req.address.0, req.operation.size()) {
            Ok(cache::Action::Respond(ResponseResult::Fault(fault)))
        } else if crosses(req.address.0 + (req.operation.size() - 1) as u64) {
            Ok(cache::Action::Respond(ResponseResult::Fault(
                Fault::CrossesRoute,
            )))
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
        let action = match action {
            Ok(action) => action,
            Err(stall) => {
                cache.stalled.push_back((tx, Wait::Resource(stall)));
                return Ok(());
            }
        };
        cache.lookup_order.retain(|pending| *pending != tx);
        let candidate = if cfg.next_line_prefetch
            && cached
            && matches!(
                action,
                cache::Action::Send(..) | cache::Action::Replace { .. }
            )
            && matches!(
                req.operation,
                Operation::Read { .. } | Operation::Fetch { .. }
            )
            && prefetch_allowed
            && !cache
                .transfers
                .values()
                .any(|transfer| matches!(transfer, Transfer::Prefetch))
        {
            let bytes = cfg.line_bytes as u64;
            let base = req.address.0 & !(bytes - 1);
            base.checked_add(bytes)
                .filter(|next| coverage.contains(next) && next >> 12 == base >> 12)
                .map(|next| (next, cfg.line_bytes))
        } else {
            None
        };
        self.cache_action(port, tx, action, delay, None)?;
        if let Some((address, size)) = candidate
            && self
                .route(address, size)
                .is_ok_and(|base| self.routes[&base].kind == MemoryKind::Ram)
        {
            let now = self.queue.now().0;
            let at = Tick(
                self.caches
                    .get_mut(&port)
                    .unwrap()
                    .tag_ready(now, TagAccess::Lookup)?,
            );
            let tx = self.reserve_background(
                port,
                tx,
                address,
                Operation::Read { size },
                Transfer::Prefetch,
                at,
            )?;
            self.queue
                .schedule(at, COMPLETE, CacheEvent::Prefetch(tx).into())?;
        }
        self.retry_cache(port)
    }

    fn reserve_background(
        &mut self,
        port: SourceId,
        parent: usize,
        address: u64,
        operation: Operation,
        transfer: Transfer,
        issue_at: Tick,
    ) -> Result<usize, String> {
        let request = &self.transactions[&parent].record.request;
        let (source, id) = (request.source, request.id);
        let child = self.reserve(
            Request {
                source: port,
                initiator: None,
                id: self.next_tx as u64,
                address: crate::address::PhysicalAddress(address),
                operation,
                priority: 0,
            },
            issue_at.0,
        )?;
        let record = &mut self.transactions.get_mut(&child).unwrap().record;
        record.parent_source = Some(source);
        record.parent_id = Some(id);
        self.caches
            .get_mut(&port)
            .unwrap()
            .transfers
            .insert(child, transfer);
        self.in_flight += 1;
        Ok(child)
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
                if at == now && cache.queued_accesses == 0 {
                    let action = cache.model.complete_access(tx);
                    return self.cache_action(port, tx, action, 0, exit);
                }
                cache.queued_accesses += 1;
                self.queue
                    .schedule(Tick(at), COMPLETE, CacheEvent::Access(tx).into())
            }
            cache::Action::Merged(leader) => {
                let primary = &self.transactions[&leader].record.request;
                let key = (primary.source, primary.id);
                self.transactions.get_mut(&tx).unwrap().record.merged_into = Some(key);
                Ok(())
            }
            cache::Action::Blocked => unreachable!("serial cache lookup"),
            cache::Action::Replace { fill, victim, data } => {
                self.cache_action(
                    port,
                    tx,
                    cache::Action::Send(fill, Operation::Read { size: data.len() }),
                    0,
                    None,
                )?;
                let now = self.queue.now().0;
                let ready = Tick(self.caches.get_mut(&port).unwrap().data_ready(now)?);
                let demand_address = self.transactions[&tx].record.request.address.0;
                let child = self.reserve_background(
                    port,
                    tx,
                    victim,
                    Operation::Write { data },
                    Transfer::Writeback { demand_address },
                    ready,
                )?;
                self.queue
                    .schedule(ready, SOURCE, CacheEvent::Issue(child).into())
            }
            cache::Action::Send(address, operation) => {
                let child = self.next_tx;
                self.next_tx = child
                    .checked_add(1)
                    .ok_or("transaction sequence exhausted")?;
                let cache = self.caches.get_mut(&port).unwrap();
                cache.transfers.insert(child, Transfer::Demand(tx));
                let parent = &self.transactions[&tx].record.request;
                let initiator = if cache.model.bypass == Some(tx) {
                    parent.initiator
                } else {
                    None
                };
                let now = self.queue.now().0;
                let issue_at = now.checked_add(delay).ok_or("cache issue tick overflow")?;
                self.transactions.insert(
                    child,
                    TrackedTransaction::new(
                        Request {
                            source: port,
                            initiator,
                            id: child as u64,
                            address: crate::address::PhysicalAddress(address),
                            operation,
                            priority: 0,
                        },
                        issue_at,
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
            cache::Action::HitRespond(result) => {
                self.transactions.get_mut(&tx).unwrap().record.result = Some(result);
                self.queue.schedule_after(
                    Tick(delay),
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
            if let Err(error) = self.start_cache(next, port, true) {
                self.caches.get_mut(&port).unwrap().waiting.push_front(next);
                return Err(error);
            }
        }
        Ok(())
    }

    fn finish_transfer(&mut self, child: usize, exit: Option<u64>) -> Result<(), String> {
        let record = &mut self.transactions.get_mut(&child).unwrap().record;
        let port = record.request.source;
        let cache = self.caches.get_mut(&port).unwrap();
        let transfer = cache
            .transfers
            .remove(&child)
            .expect("accepted cache transfer");
        let result = record.result.take().expect("completed cache transfer");
        if self.trace {
            record.result = Some(result.clone());
        }
        let outcome = match transfer {
            Transfer::Demand(parent) => cache.model.complete_for(parent, result),
            Transfer::Prefetch => cache.model.complete_for(child, result),
            Transfer::Writeback { .. } => cache
                .model
                .complete_writeback(record.request.address.0, &result)
                .map(|()| Vec::new()),
        };
        let action = match outcome {
            Ok(action) => action,
            Err(error) => {
                let (source, id, address) = match transfer {
                    Transfer::Writeback { demand_address } => (
                        record.parent_source.unwrap(),
                        record.parent_id.unwrap(),
                        demand_address,
                    ),
                    Transfer::Prefetch => (port, record.request.id, record.request.address.0),
                    Transfer::Demand(parent) => {
                        let req = &self.transactions[&parent].record.request;
                        (req.source, req.id, req.address.0)
                    }
                };
                self.failure = Some(RunFailure {
                    component: cache.name.clone(),
                    source,
                    id,
                    address,
                    writeback_address: error.writeback_address,
                    message: error.message,
                });
                self.stopping.get_or_insert(StopReason::SimulationError);
                return Ok(());
            }
        };
        let completed = self.transactions.remove(&child).unwrap().record;
        if !matches!(transfer, Transfer::Demand(_)) {
            self.finish_live(port, completed.request.id);
        }
        if self.trace {
            self.completed_transfers.push(completed);
        }
        for (tx, action) in action {
            self.cache_action(port, tx, action, 0, exit)?;
        }
        self.retry_cache(port)
    }

    fn cache_access(&mut self, tx: usize) -> Result<(), String> {
        let port = self.transactions[&tx].cache_receiver.expect("cache access");
        let cache = self.caches.get_mut(&port).unwrap();
        cache.queued_accesses -= 1;
        let action = cache.model.complete_access(tx);
        self.cache_action(port, tx, action, 0, None)?;
        self.retry_cache(port)
    }

    fn retry_cache(&mut self, port: SourceId) -> Result<(), String> {
        let cache = self.caches.get_mut(&port).unwrap();
        if cache.stalled.is_empty() {
            return Ok(());
        }
        let mut pending = std::mem::take(&mut cache.stalled);
        let result = self.retry_batch(port, &mut pending);
        if !pending.is_empty() {
            self.caches
                .get_mut(&port)
                .unwrap()
                .stalled
                .append(&mut pending);
        }
        result
    }

    fn retry_batch(
        &mut self,
        port: SourceId,
        pending: &mut VecDeque<(usize, Wait)>,
    ) -> Result<(), String> {
        while let Some(&(tx, ref wait)) = pending.front() {
            let ready = match wait {
                Wait::Order => !self.blocked_by_older(port, tx),
                Wait::Resource(stall) => self.caches[&port].model.ready(stall),
            };
            let cache = self.caches.get_mut(&port).unwrap();
            if !ready {
                cache.stalled.push_back(pending.pop_front().unwrap());
                continue;
            }
            let now = self.queue.now().0;
            let address = self.transactions[&tx].record.request.address;
            let at = if cache.config.coverage().contains(&address.0) {
                cache.tag_ready(now, TagAccess::Retry)?
            } else {
                now
            };
            if at > now {
                self.queue
                    .schedule(Tick(at), COMPLETE, CacheEvent::Lookup(tx).into())?;
            }
            pending.pop_front();
            if at == now {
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
        let transfer = *cache
            .transfers
            .get(&tx)
            .ok_or_else(|| format!("{} received an unexpected response for {tx}", cache.name))?;
        let install = match transfer {
            Transfer::Demand(parent) => cache.model.waiting_for_fill(parent),
            Transfer::Prefetch => true,
            Transfer::Writeback { .. } => false,
        } && matches!(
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
                CacheEvent::Install { child: tx, exit }.into(),
            )?;
            return Ok(true);
        }
        self.finish_transfer(tx, exit)?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn single_tag_port(slots: usize, interval: u64) -> System<'static> {
        let mut system = System::new(vec![0, 1, 2, 3]).unwrap();
        let config = serde_json::from_value(serde_json::json!({
            "read_only":false,"start":0,"size_bytes":8,"line_bytes":4,"sets":2,
            "lookup_latency":1,"response_latency":0,"bypass_latency":0,"install_latency":0,
            "observe":[],"demand_slots":slots,"tag_ports":{"ports":1,"issue_interval":interval}
        }))
        .unwrap();
        system.add_cache(1, "data".into(), config, 1).unwrap();
        system
    }

    fn read(system: &mut System<'_>, source: SourceId, address: u64) -> usize {
        system
            .reserve(
                Request {
                    source,
                    initiator: None,
                    id: 0,
                    address: crate::address::PhysicalAddress(address),
                    operation: Operation::Read { size: 1 },
                    priority: 0,
                },
                0,
            )
            .unwrap()
    }

    #[test]
    fn stalled_lookup_overflow_preserves_the_fill_waiter_and_its_successor() {
        for (interval, error, accesses) in [
            (1 << 62, "array issue tick overflow", 4),
            (1, "event sequence exhausted", 5),
        ] {
            let mut system = single_tag_port(3, interval);
            let mut state = serde_json::to_value(Queue::<()>::new()).unwrap();
            state["next_sequence"] = (u64::MAX - 4).into();
            let queue: Queue<()> = serde_json::from_value(state).unwrap();
            system.queue = queue.try_map(|_, _| unreachable!()).unwrap();
            let leader = 99;
            let model = &mut system.caches.get_mut(&1).unwrap().model;
            assert!(matches!(
                model.lookup_for(leader, None, 0, Operation::Read { size: 1 }, true),
                Ok(cache::Action::Send(..))
            ));
            let independent = read(&mut system, 3, 4);
            let first = read(&mut system, 0, 0);
            let second = read(&mut system, 2, 0);
            for tx in [independent, first, second] {
                system.start_cache(tx, 1, false).unwrap();
            }
            for _ in 0..3 {
                let (_, Event::Model(event)) = system.queue.pop().unwrap() else {
                    panic!("expected a tag lookup");
                };
                event.deliver(&mut system).unwrap();
            }
            let cache = system.caches.get_mut(&1).unwrap();
            assert_eq!(cache.model.stats.mshr_full, 1);
            assert_eq!(cache.model.stats.target_list_full, 1);
            cache
                .model
                .complete_for(leader, ResponseResult::Fault(Fault::Unmapped))
                .unwrap();
            assert_eq!(system.retry_cache(1).unwrap_err(), error);
            let cache = &system.caches[&1];
            assert_eq!(cache.lookup_order, [independent, first, second]);
            assert_eq!(cache.stalled.len(), 2);
            assert!(
                matches!(cache.stalled[0], (id, Wait::Resource(cache::Stall::Fill(fill))) if id == first && fill == leader)
            );
            assert!(matches!(cache.stalled[1], (id, Wait::Order) if id == second));
            assert_eq!(cache.model.stats.tag_accesses, accesses);
            assert!(
                matches!(system.queue.pop(), Some((_, Event::Model(ModelEvent::Cache(CacheEvent::Lookup(id))))) if id == independent)
            );
            assert!(system.queue.is_empty());
        }
    }

    #[test]
    fn failed_tag_reservation_keeps_the_retry_queued() {
        let mut system = single_tag_port(1, u64::MAX);
        let first = read(&mut system, 0, 0);
        let second = read(&mut system, 2, 0);
        system.start_cache(first, 1, false).unwrap();
        system.start_cache(second, 1, false).unwrap();
        assert_eq!(
            system.release_cache(1).unwrap_err(),
            "array completion tick overflow"
        );
        let cache = &system.caches[&1];
        assert_eq!(cache.waiting, [second]);
        assert_eq!(cache.active, 0);
        assert_eq!(cache.model.stats.accepted, 1);
        assert_eq!(system.transactions[&second].record.accepted_at, None);
    }

    #[test]
    fn scan_overflow_counts_only_issued_tags_and_cannot_admit_a_demand() {
        let mut system = single_tag_port(1, u64::MAX);
        let cache = system.caches.get_mut(&1).unwrap();
        assert_eq!(
            cache.tag_ready(0, TagAccess::Scan).unwrap_err(),
            "array completion tick overflow"
        );
        assert_eq!(cache.model.stats.tag_accesses, 1);
        assert_eq!(cache.model.stats.tag_wait_ticks, 0);
        let tx = read(&mut system, 0, 0);
        assert_eq!(
            system.start_cache(tx, 1, false).unwrap_err(),
            "array completion tick overflow"
        );
        let cache = &system.caches[&1];
        assert_eq!(cache.model.stats.accepted, 0);
        assert_eq!(cache.model.stats.tag_accesses, 1);
        assert!(cache.save().is_ok());
        let tracked = &system.transactions[&tx];
        assert_eq!(tracked.cache_receiver, None);
        assert_eq!(tracked.record.accepted_at, None);
    }
}
