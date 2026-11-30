use super::*;
use crate::sim::Queue;
use std::collections::{BTreeMap, BTreeSet, VecDeque};

struct Lane {
    capacity: usize,
    occupied: usize,
    next_port: usize,
    pending: Vec<usize>,
    scheduled: bool,
}

impl Lane {
    fn new(capacity: usize) -> Self {
        Self {
            capacity,
            occupied: 0,
            next_port: 0,
            pending: Vec::new(),
            scheduled: false,
        }
    }
}

struct Mounted<'a> {
    end: u64,
    target: Box<dyn MemoryTarget + 'a>,
    lanes: Vec<Lane>,
}

// Every same-tick completion precedes callbacks, arrivals, and arbitration.
const COMPLETE: u8 = 0;
const RESPOND: u8 = 1;
const SOURCE: u8 = 2;
const ARBITRATE: u8 = 3;

#[derive(Clone, Copy)]
struct Slot {
    base: u64,
    lane: usize,
}

/// A component owns its event state. Its next callback must advance simulation time.
pub trait PrivateComponent {
    fn on_wake(&mut self, at: crate::clock::Tick) -> Result<Option<NonZeroU64>, String>;
}

struct PortCache {
    model: cache::L1,
    config: cache::Config,
    name: String,
    busy_since: Option<u64>,
    transfer: Option<(usize, usize)>,
    offer_limit: usize,
    waiting: VecDeque<usize>,
}

enum Event {
    CacheLookup(usize),
    CacheIssue(usize),
    CacheInstall {
        child: usize,
        parent: usize,
        exit: Option<u64>,
    },
    CacheResponse(usize, Option<u64>),
    HopGrant(usize),
    Forward {
        hop: usize,
        tx: usize,
    },
    Return {
        hop: usize,
        tx: usize,
        exit: Option<u64>,
    },
    Private(usize),
    Wake(SourceId),
    Arrival(Request),
    Arbitrate(Slot),
    Complete {
        tx: usize,
        slot: Result<Slot, Fault>,
    },
    RouterResponse {
        tx: usize,
        exit: Option<u64>,
    },
    Respond {
        tx: usize,
        exit: Option<u64>,
    },
}

pub struct System<'a> {
    queue: Queue<Event>,
    private: Vec<Box<dyn PrivateComponent + 'a>>,
    starts: BTreeMap<String, (u64, usize)>,
    source_starts: BTreeMap<usize, (u64, SourceId)>,
    additional_outputs: BTreeMap<(SourceId, usize), SourceId>,
    owners: BTreeMap<SourceId, SourceId>,
    clocks: BTreeMap<SourceId, crate::clock::CpuClock>,
    network: fabric::Network,
    arbiters: Vec<fabric::Arbiter>,
    awakened: BTreeSet<usize>,
    paths: BTreeMap<usize, Vec<usize>>,
    ram_waiters: BTreeSet<usize>,
    target_phase: usize,
    response_latency: u64,
    ranks: BTreeMap<SourceId, usize>,
    sources: BTreeMap<SourceId, Box<dyn Source + 'a>>,
    routes: BTreeMap<u64, Mounted<'a>>,
    transactions: BTreeMap<usize, Transaction>,
    caches: BTreeMap<SourceId, PortCache>,
    trace: bool,
    next_tx: usize,
    stats: TransactionStats,
    live: BTreeSet<(SourceId, u64)>,
    in_flight: usize,
    exit_latched: bool,
    stopping: Option<StopReason>,
}

impl<'a> System<'a> {
    pub fn new(port_order: Vec<SourceId>) -> Result<Self, String> {
        let mut ranks = BTreeMap::new();
        for (rank, id) in port_order.into_iter().enumerate() {
            if ranks.insert(id, rank).is_some() {
                return Err(format!("duplicate request port for source {id}"));
            }
        }
        Ok(Self {
            queue: Queue::new(),
            private: Vec::new(),
            starts: BTreeMap::new(),
            source_starts: BTreeMap::new(),
            additional_outputs: BTreeMap::new(),
            owners: BTreeMap::new(),
            clocks: BTreeMap::new(),
            network: fabric::Network::default(),
            arbiters: Vec::new(),
            awakened: BTreeSet::new(),
            paths: BTreeMap::new(),
            ram_waiters: BTreeSet::new(),
            target_phase: usize::from(ARBITRATE),
            response_latency: 0,
            ranks,
            sources: BTreeMap::new(),
            routes: BTreeMap::new(),
            transactions: BTreeMap::new(),
            caches: BTreeMap::new(),
            trace: true,
            next_tx: 0,
            stats: TransactionStats::default(),
            live: BTreeSet::new(),
            in_flight: 0,
            exit_latched: false,
            stopping: None,
        })
    }

    /// Response transit time across the board's shared router.
    pub fn with_response_latency(mut self, latency: crate::clock::Tick) -> Self {
        self.response_latency = latency.0;
        self
    }

    pub(crate) fn with_network(mut self, network: fabric::Network) -> Self {
        self.arbiters = network
            .hops
            .iter()
            .map(|h| fabric::Arbiter::new(&h.offer_limits, h.capacity))
            .collect();
        self.target_phase = usize::from(ARBITRATE) + network.hops.len() * 2;
        self.network = network;
        self
    }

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

    fn start_cache(&mut self, tx: usize) -> Result<(), String> {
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
            Event::CacheLookup(tx),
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
                        request: Request {
                            source: port,
                            id: child as u64,
                            address,
                            operation,
                        },
                        arrived_at: now,
                        accepted_at: Some(now),
                        completed_at: None,
                        result: None,
                        attempts: vec![],
                        retries: vec![],
                    },
                );
                self.queue
                    .schedule_after(delay, SOURCE, Event::CacheIssue(child))
            }
            cache::Action::Respond(result) => {
                self.transactions.get_mut(&tx).unwrap().result = Some(result);
                let latency = self.caches[&port]
                    .config
                    .response_latency
                    .checked_add(delay)
                    .ok_or("L1 response time overflow")?;
                self.queue
                    .schedule_after(latency, RESPOND, Event::CacheResponse(tx, exit))
            }
        }
    }

    fn cache_response(&mut self, tx: usize, exit: Option<u64>) -> Result<(), String> {
        let now = self.queue.now();
        let record = self.transactions.get_mut(&tx).unwrap();
        record.completed_at = Some(now);
        self.schedule_delivery(now, tx, exit)
    }

    fn release_cache(&mut self, port: SourceId, accepted_at: u64) -> Result<(), String> {
        let now = self.queue.now();
        let cache = self.caches.get_mut(&port).unwrap();
        cache.model.stats.occupied_ticks += now - accepted_at;
        cache.busy_since = None;
        if self.stopping.is_none()
            && let Some(next) = cache.waiting.pop_front()
        {
            self.stats.retries += 1;
            if self.trace {
                self.transactions.get_mut(&next).unwrap().retries.push(now);
            }
            self.start_cache(next)?;
        }
        Ok(())
    }

    fn schedule_hop(&mut self, hop: usize) -> Result<(), String> {
        if !self.arbiters[hop].scheduled {
            self.arbiters[hop].scheduled = true;
            self.queue.schedule_phase(
                self.queue.now(),
                usize::from(ARBITRATE) + 2 * self.network.hops[hop].depth,
                Event::HopGrant(hop),
            )?;
        }
        Ok(())
    }

    fn offer(&mut self, input: fabric::Ingress, tx: usize) -> Result<(), String> {
        self.arbiters[input.hop].offer(input.rank, tx)?;
        self.schedule_hop(input.hop)
    }

    fn grant_hop(&mut self, hop: usize) -> Result<(), String> {
        let at = self.queue.now();
        let grants =
            self.arbiters[hop].arbitrate(self.awakened.remove(&hop), |tx, retry, accepted| {
                let record = self.transactions.get_mut(&tx).expect("live transaction");
                self.stats.retries += u64::from(retry);
                if retry && self.trace {
                    record.retries.push(at);
                }
                self.stats.rejected += u64::from(!accepted);
                if self.trace && (!accepted || record.accepted_at.is_none()) {
                    record.attempts.push(at);
                }
            });
        for tx in grants {
            let record = self.transactions.get_mut(&tx).expect("live transaction");
            if record.accepted_at.is_none() {
                if self.stopping.is_some() {
                    self.release_hop(hop)?;
                    continue;
                }
                self.stats.accept(&record.request.operation);
                record.accepted_at = Some(at);
                self.in_flight += 1;
            }
            let stats = &mut self.arbiters[hop].stats;
            stats.accepted += 1;
            if let Operation::Write { data } = &record.request.operation {
                stats.request_bytes += data.len() as u64;
            }
            self.paths.entry(tx).or_default().push(hop);
            let stage = &self.network.hops[hop];
            let send_at = at
                .checked_add(stage.forward)
                .ok_or("interconnect forwarding tick overflow")?;
            self.queue.schedule_phase(
                send_at,
                usize::from(ARBITRATE) + 2 * stage.depth + 1,
                Event::Forward { hop, tx },
            )?;
        }
        Ok(())
    }

    fn forward(&mut self, hop: usize, tx: usize) -> Result<(), String> {
        let req = &self.transactions[&tx].request;
        let next = range_end(req.address, req.operation.size()).and_then(|end| {
            let link = self.network.hops[hop]
                .links
                .iter()
                .find(|l| l.range.contains(&req.address))
                .ok_or(Fault::Unmapped)?;
            if !link.range.contains(&end) {
                return Err(Fault::CrossesRoute);
            }
            Ok(link.next)
        });
        self.arbiters[hop].stats.forwarded += u64::from(next.is_ok());
        match next {
            Ok(Some(input)) => self.offer(input, tx),
            Ok(None) => self.enqueue_target(tx, self.slot(req)),
            Err(fault) => self.accept(tx, Err(fault), 1),
        }
    }

    fn release_hop(&mut self, hop: usize) -> Result<(), String> {
        if self.arbiters[hop].release() {
            self.awakened.insert(hop);
            self.schedule_hop(hop)?;
        }
        Ok(())
    }

    fn return_response(&mut self, tx: usize, exit: Option<u64>) -> Result<(), String> {
        if let Some(hop) = self.paths.get_mut(&tx).and_then(Vec::pop) {
            self.queue.schedule_after(
                self.network.hops[hop].response,
                RESPOND,
                Event::Return { hop, tx, exit },
            )
        } else {
            self.paths.remove(&tx);
            self.schedule_delivery(self.queue.now(), tx, exit)
        }
    }

    /// Disable historical transaction storage; statistics still include live work.
    pub fn with_trace(mut self, trace: bool) -> Self {
        self.trace = trace;
        self
    }

    pub fn add_component(
        &mut self,
        name: &str,
        first: crate::clock::Tick,
        component: impl PrivateComponent + 'a,
    ) -> Result<(), String> {
        if self.starts.contains_key(name) {
            return Err(format!("duplicate private component {name}"));
        }
        let id = self.private.len();
        self.starts.insert(name.to_owned(), (first.0, id));
        self.private.push(Box::new(component));
        Ok(())
    }

    pub fn add_source(
        &mut self,
        id: SourceId,
        first_at: u64,
        source: impl Source + 'a,
    ) -> Result<(), String> {
        if !self.ranks.contains_key(&id) {
            return Err(format!("source {id} has no request port"));
        }
        if self.sources.contains_key(&id) || self.owners.contains_key(&id) {
            return Err(format!("source {id} is already registered"));
        }
        self.source_starts.insert(self.ranks[&id], (first_at, id));
        self.sources.insert(id, Box::new(source));
        Ok(())
    }

    pub fn bind_output(
        &mut self,
        owner: SourceId,
        index: usize,
        port: SourceId,
    ) -> Result<(), String> {
        if index == 0
            || !self.sources.contains_key(&owner)
            || !self.ranks.contains_key(&port)
            || self.sources.contains_key(&port)
            || self.owners.contains_key(&port)
            || self.additional_outputs.contains_key(&(owner, index))
        {
            return Err(format!("invalid output {owner}.{index} for port {port}"));
        }
        self.additional_outputs.insert((owner, index), port);
        self.owners.insert(port, owner);
        Ok(())
    }

    pub fn set_input_clock(
        &mut self,
        owner: SourceId,
        clock: crate::clock::CpuClock,
    ) -> Result<(), String> {
        if !self.sources.contains_key(&owner) {
            return Err(format!("unknown source {owner}"));
        }
        self.clocks.insert(owner, clock);
        Ok(())
    }

    pub fn add_route(&mut self, Route { base, target }: Route) -> Result<(), String> {
        let (size, latency, capacities, bank_bytes) = match target {
            Target::FixedRam {
                size_bytes,
                latency,
                capacity,
            } if capacity > 0 => (size_bytes, latency, vec![capacity], None),
            Target::BankedRam {
                size_bytes,
                latency,
                bank_bytes,
            } if bank_bytes > 0 && bank_bytes < size_bytes => {
                (size_bytes, latency, vec![1, 1], Some(bank_bytes))
            }
            Target::ExitMmio { width, latency } if matches!(width, 1 | 2 | 4 | 8) => {
                (width, latency, vec![1], None)
            }
            _ => return Err(format!("invalid target configuration at {base:#x}")),
        };
        let Some(latency) = NonZeroU64::new(latency).filter(|_| size > 0) else {
            return Err(format!(
                "target at {base:#x} needs positive size and latency"
            ));
        };
        if matches!(target, Target::ExitMmio { .. }) && !base.is_multiple_of(size as u64) {
            return Err(format!(
                "exit register at {base:#x} needs {size}-byte alignment"
            ));
        }
        let end = self.route_end(base, size)?;
        let target: Box<dyn MemoryTarget + 'a> = match target {
            Target::ExitMmio { .. } => Box::new(ExitRegister {
                width: size,
                latency,
            }),
            _ => {
                let mut bytes = Vec::new();
                bytes
                    .try_reserve_exact(size)
                    .map_err(|err| err.to_string())?;
                bytes.resize(size, 0);
                Box::new(Ram {
                    bytes,
                    bank_bytes,
                    latency,
                })
            }
        };
        self.mount(base, end, &capacities, target);
        Ok(())
    }

    /// Register a Rust target with one positive capacity per lane, in lane-index order.
    pub fn add_target(
        &mut self,
        base: u64,
        size_bytes: usize,
        lane_capacities: &[usize],
        target: impl MemoryTarget + 'a,
    ) -> Result<(), String> {
        let end = self.route_end(base, size_bytes)?;
        if lane_capacities.is_empty() || lane_capacities.contains(&0) {
            return Err(format!(
                "target at {base:#x} needs lanes with positive capacities"
            ));
        }
        self.mount(base, end, lane_capacities, Box::new(target));
        Ok(())
    }

    fn route_end(&self, base: u64, size: usize) -> Result<u64, String> {
        let end = range_end(base, size).map_err(|fault| format!("route {base:#x}: {fault:?}"))?;
        if let Some((other, _)) = self
            .routes
            .range(..=end)
            .next_back()
            .filter(|(_, route)| route.end >= base)
        {
            return Err(format!("route {base:#x} overlaps route {other:#x}"));
        }
        Ok(end)
    }

    fn mount(
        &mut self,
        base: u64,
        end: u64,
        capacities: &[usize],
        target: Box<dyn MemoryTarget + 'a>,
    ) {
        self.routes.insert(
            base,
            Mounted {
                end,
                target,
                lanes: capacities.iter().copied().map(Lane::new).collect(),
            },
        );
    }

    /// Initialize a span inside one RAM route during assembly.
    pub fn load_ram(&mut self, address: u64, data: &[u8]) -> Result<(), String> {
        if data.is_empty() {
            return Ok(());
        }
        let base = self
            .route(address, data.len())
            .map_err(|fault| format!("RAM initialization at {address:#x}: {fault:?}"))?;
        let offset = (address - base) as usize;
        self.routes
            .get_mut(&base)
            .unwrap()
            .target
            .initialize(offset, data)
            .map_err(|err| format!("RAM initialization at {address:#x}: {err}"))
    }

    pub fn run(mut self, limits: RunLimits) -> Result<RunResult, String> {
        if let Some(id) = self
            .ranks
            .keys()
            .find(|id| !self.sources.contains_key(id) && !self.owners.contains_key(id))
        {
            return Err(format!("request port for source {id} is unbound"));
        }
        for (_, (first, id)) in std::mem::take(&mut self.source_starts) {
            self.queue.schedule(first, SOURCE, Event::Wake(id))?;
        }
        for (_, (first, id)) in std::mem::take(&mut self.starts) {
            self.queue.schedule(first, SOURCE, Event::Private(id))?;
        }
        let mut events = 0;
        let mut tick = self.queue.now();
        let stop = loop {
            if self.in_flight == 0
                && let Some(stop) = self.stopping.take()
            {
                break stop;
            }
            if self.queue.is_empty() {
                debug_assert!(self.live.is_empty());
                break StopReason::Idle;
            }
            if events == limits.events {
                break StopReason::EventLimit;
            }
            let (at, event) = self.queue.pop().unwrap();
            if at > limits.ticks {
                tick = limits.ticks;
                break StopReason::TickLimit;
            }
            tick = at;
            events += 1;
            match event {
                Event::CacheLookup(tx) => self.cache_lookup(tx)?,
                Event::CacheInstall {
                    child,
                    parent,
                    exit,
                } => self.finish_transfer(child, parent, exit)?,
                Event::CacheIssue(tx) => self.issue(tx)?,
                Event::CacheResponse(tx, exit) => self.cache_response(tx, exit)?,
                Event::HopGrant(hop) => self.grant_hop(hop)?,
                Event::Forward { hop, tx } => self.forward(hop, tx)?,
                Event::Return { hop, tx, exit } => {
                    let stats = &mut self.arbiters[hop].stats;
                    stats.responses += 1;
                    if let Some(ResponseResult::ReadData(data)) = &self.transactions[&tx].result {
                        stats.response_bytes += data.len() as u64;
                    }
                    self.release_hop(hop)?;
                    self.return_response(tx, exit)?;
                }
                Event::Arbitrate(slot)
                    if !self.network.hops.is_empty() || !self.caches.is_empty() =>
                {
                    self.arbitrate(slot)?
                }
                Event::Complete { tx, slot } => self.complete(tx, slot)?,
                Event::RouterResponse { tx, exit } => self.schedule_delivery(at, tx, exit)?,
                Event::Respond { tx, exit } => self.respond(tx, exit)?,
                _ if self.stopping.is_some() => {}
                Event::Private(id) => {
                    if let Some(delay) = self.private[id].on_wake(crate::clock::Tick(at))? {
                        self.queue
                            .schedule_after(delay.get(), SOURCE, Event::Private(id))?;
                    }
                }
                Event::Wake(id) => self.notify(id, SourceEvent::Wake)?,
                Event::Arrival(request) => self.arrive(request)?,
                Event::Arbitrate(slot) => self.arbitrate(slot)?,
            }
        };
        let mut observations = BTreeMap::new();
        if matches!(stop, StopReason::Idle | StopReason::Exit(0)) && self.in_flight == 0 {
            for cache in self.caches.values() {
                let mut bytes = Vec::new();
                for &address in &cache.config.observe {
                    let base = self.route(address, 1).map_err(|_| "unmapped observation")?;
                    let backing = self.routes[&base]
                        .target
                        .observe((address - base) as usize)
                        .ok_or("observation requires RAM")?;
                    bytes.push((
                        address,
                        backing,
                        cache.model.observe(address).unwrap_or(backing),
                    ));
                }
                observations.insert(cache.name.clone(), bytes);
            }
        }
        for cache in self.caches.values_mut() {
            if let Some(since) = cache.busy_since {
                cache.model.stats.occupied_ticks += tick - since;
            }
            if let Some((child, _)) = cache.transfer {
                self.transactions.remove(&child);
            }
        }
        Ok(RunResult {
            observations,
            caches: self
                .caches
                .into_values()
                .map(|c| (c.name, c.model.stats))
                .collect(),
            interconnects: self
                .network
                .hops
                .into_iter()
                .zip(self.arbiters)
                .map(|(h, a)| (h.name, a.stats))
                .collect(),
            stop,
            tick,
            events,
            stats: self.stats,
            transactions: if self.trace {
                self.transactions.into_values().collect()
            } else {
                Vec::new()
            },
        })
    }

    fn route(&self, address: u64, size: usize) -> Result<u64, Fault> {
        let end = range_end(address, size)?;
        let (&base, route) = self
            .routes
            .range(..=address)
            .next_back()
            .ok_or(Fault::Unmapped)?;
        if address > route.end {
            Err(Fault::Unmapped)
        } else if end > route.end {
            Err(Fault::CrossesRoute)
        } else {
            Ok(base)
        }
    }

    fn slot(&self, request: &Request) -> Result<Slot, Fault> {
        let base = self.route(request.address, request.operation.size())?;
        let offset = (request.address - base) as usize;
        let lane = self.routes[&base].target.select_lane(offset, request)?;
        Ok(Slot { base, lane })
    }

    fn notify(&mut self, id: SourceId, event: SourceEvent) -> Result<(), String> {
        let actions = self
            .sources
            .get_mut(&id)
            .unwrap()
            .on_event(self.queue.now(), event);
        if self.stopping.is_some() {
            return Ok(());
        }
        for action in actions {
            match action {
                SourceAction::Send {
                    at,
                    id: tx,
                    address,
                    operation,
                } => {
                    let index = self.sources[&id].output(&operation);
                    let port = if index == 0 {
                        id
                    } else {
                        *self
                            .additional_outputs
                            .get(&(id, index))
                            .ok_or_else(|| format!("unbound output {id}.{index}"))?
                    };
                    self.queue.schedule(
                        at,
                        SOURCE,
                        Event::Arrival(Request {
                            source: port,
                            id: tx,
                            address,
                            operation,
                        }),
                    )?;
                }
                SourceAction::WakeAt(at) => self.queue.schedule(at, SOURCE, Event::Wake(id))?,
                SourceAction::Stop(reason) => {
                    self.stopping = Some(StopReason::SourceStopped { source: id, reason });
                    break;
                }
                SourceAction::Exit(code) => {
                    self.stopping = Some(StopReason::Exit(code));
                    break;
                }
            }
        }
        Ok(())
    }

    fn arrive(&mut self, request: Request) -> Result<(), String> {
        if !self.live.insert((request.source, request.id)) {
            return Err(format!(
                "source {} reused in-flight transaction ID {}",
                request.source, request.id
            ));
        }
        let port = request.source;
        let tx = self.next_tx;
        self.next_tx = tx.checked_add(1).ok_or("transaction sequence exhausted")?;
        self.transactions.insert(
            tx,
            Transaction {
                request,
                arrived_at: self.queue.now(),
                attempts: Vec::new(),
                retries: Vec::new(),
                accepted_at: None,
                completed_at: None,
                result: None,
            },
        );
        if self.caches.contains_key(&port) {
            return self.start_cache(tx);
        }
        self.issue(tx)
    }

    fn issue(&mut self, tx: usize) -> Result<(), String> {
        let port = self.transactions[&tx].request.source;
        if let Some(&input) = self.network.entries.get(&port) {
            return self.offer(input, tx);
        }
        self.enqueue_target(tx, self.slot(&self.transactions[&tx].request))
    }

    fn enqueue_target(&mut self, tx: usize, slot: Result<Slot, Fault>) -> Result<(), String> {
        match slot {
            Ok(slot) => {
                if slot.lane >= self.routes[&slot.base].lanes.len() {
                    return Err(format!(
                        "target at {:#x} selected unconfigured lane {}",
                        slot.base, slot.lane
                    ));
                }
                self.lane_mut(slot).pending.push(tx);
                self.schedule_arbitration(slot)
            }
            Err(fault) => {
                if self.trace && self.transactions[&tx].accepted_at.is_none() {
                    self.transactions
                        .get_mut(&tx)
                        .expect("live transaction")
                        .attempts
                        .push(self.queue.now());
                }
                self.accept(tx, Err(fault), 1)
            }
        }
    }

    fn lane_mut(&mut self, slot: Slot) -> &mut Lane {
        &mut self.routes.get_mut(&slot.base).unwrap().lanes[slot.lane]
    }

    fn schedule_arbitration(&mut self, slot: Slot) -> Result<(), String> {
        let lane = self.lane_mut(slot);
        if !lane.scheduled && !lane.pending.is_empty() {
            lane.scheduled = true;
            self.queue.schedule_phase(
                self.queue.now(),
                self.target_phase,
                Event::Arbitrate(slot),
            )?;
        }
        Ok(())
    }

    fn arbitrate(&mut self, slot: Slot) -> Result<(), String> {
        let at = self.queue.now();
        let route = self.routes.get_mut(&slot.base).unwrap();
        let lane = &mut route.lanes[slot.lane];
        lane.scheduled = false;
        let (mut available, mut cursor) = (lane.capacity - lane.occupied, lane.next_port);
        let retry_waiters = available > 0;
        let mut ready = BTreeMap::<usize, VecDeque<usize>>::new();
        let mut blocked = Vec::new();
        for tx in std::mem::take(&mut lane.pending) {
            let record = self.transactions.get_mut(&tx).expect("live transaction");
            let retry = self.ram_waiters.contains(&tx);
            if !retry || retry_waiters {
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

        // Each port keeps FIFO order; each grant moves the cursor to the next port.
        let mut accepted = Vec::new();
        while available > 0 && !ready.is_empty() {
            let (&rank, _) = ready
                .range(cursor..)
                .next()
                .or_else(|| ready.first_key_value())
                .unwrap();
            let txs = ready.get_mut(&rank).unwrap();
            accepted.push(txs.pop_front().unwrap());
            if txs.is_empty() {
                ready.remove(&rank);
            }
            available -= 1;
            cursor = (rank + 1) % self.ranks.len();
        }
        for rejected in ready.into_values() {
            self.stats.rejected += rejected.len() as u64;
            blocked.extend(rejected);
        }
        lane.pending = blocked;
        lane.next_port = cursor;
        lane.occupied += accepted.len();
        for tx in accepted {
            self.ram_waiters.remove(&tx);
            if self.trace && self.transactions[&tx].accepted_at.is_some() {
                self.transactions
                    .get_mut(&tx)
                    .expect("live transaction")
                    .attempts
                    .pop();
            }
            let request = &self.transactions[&tx].request;
            let offset = (request.address - slot.base) as usize;
            let latency = self.routes[&slot.base]
                .target
                .service_latency(at, offset, request);
            self.accept(tx, Ok(slot), latency.get())?;
        }
        Ok(())
    }

    fn accept(&mut self, tx: usize, slot: Result<Slot, Fault>, latency: u64) -> Result<(), String> {
        let at = self.queue.now();
        let complete_at = at
            .checked_add(latency)
            .ok_or_else(|| format!("completion tick overflow at {at}"))?;
        self.queue
            .schedule(complete_at, COMPLETE, Event::Complete { tx, slot })?;
        if self.transactions[&tx].accepted_at.is_none() {
            self.stats.accept(&self.transactions[&tx].request.operation);
            self.transactions
                .get_mut(&tx)
                .expect("live transaction")
                .accepted_at = Some(at);
            self.in_flight += 1;
        }
        if let Ok(slot) = slot {
            let request = &self.transactions[&tx].request;
            self.routes.get_mut(&slot.base).unwrap().target.accepted(
                at,
                (request.address - slot.base) as usize,
                request,
            );
        }
        Ok(())
    }

    fn complete(&mut self, tx: usize, slot: Result<Slot, Fault>) -> Result<(), String> {
        let at = self.queue.now();
        let record = self.transactions.get_mut(&tx).expect("live transaction");
        let mut exit = None;
        let result = match slot {
            Err(fault) => ResponseResult::Fault(fault),
            Ok(slot) => {
                let route = self.routes.get_mut(&slot.base).unwrap();
                route.lanes[slot.lane].occupied -= 1;
                let offset = (record.request.address - slot.base) as usize;
                match route.target.complete(at, offset, &record.request) {
                    TargetCompletion::Respond(result) => result,
                    TargetCompletion::Exit(_) if self.exit_latched => {
                        ResponseResult::Fault(Fault::ExitAlreadyRequested)
                    }
                    TargetCompletion::Exit(code) => {
                        exit = Some(code);
                        self.exit_latched = true;
                        ResponseResult::WriteAck
                    }
                }
            }
        };
        record.completed_at = Some(at);
        record.result = Some(result);
        if self.paths.contains_key(&tx) {
            self.return_response(tx, exit)?;
        } else if self.response_latency == 0 {
            self.schedule_delivery(at, tx, exit)?;
        } else {
            self.queue.schedule_after(
                self.response_latency,
                RESPOND,
                Event::RouterResponse { tx, exit },
            )?;
        }
        if let Ok(slot) = slot {
            self.schedule_arbitration(slot)?;
        }
        Ok(())
    }

    fn schedule_delivery(&mut self, at: u64, tx: usize, exit: Option<u64>) -> Result<(), String> {
        let port = self.transactions[&tx].request.source;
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
                return self.queue.schedule_after(
                    cache.config.install_latency,
                    COMPLETE,
                    Event::CacheInstall {
                        child: tx,
                        parent,
                        exit,
                    },
                );
            }
            return self.finish_transfer(tx, parent, exit);
        }
        let port = self.transactions[&tx].request.source;
        let owner = self.owners.get(&port).copied().unwrap_or(port);
        let delivery = if let Some(clock) = self.clocks.get(&owner) {
            clock
                .edge_at_or_after(crate::clock::Tick(at))
                .ok_or("response edge tick overflow")?
                .0
        } else {
            at
        };
        self.queue
            .schedule(delivery, RESPOND, Event::Respond { tx, exit })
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
        let action = cache.model.complete(child.result.unwrap()).map_err(|e| {
            let context = format!("{} demand {}:{}: {e}", cache.name, demand.source, demand.id);
            match &self.stopping {
                Some(stop) => format!("draining after {stop:?}: {context}"),
                None => context,
            }
        })?;
        self.cache_action(parent, action, 0, exit)
    }

    fn respond(&mut self, tx: usize, exit: Option<u64>) -> Result<(), String> {
        let record = &self.transactions[&tx];
        let response = Response {
            source: record.request.source,
            id: record.request.id,
            result: record.result.clone().unwrap(),
        };
        let port = response.source;
        let accepted_at = record
            .accepted_at
            .expect("response to an accepted transaction");
        let owner = self
            .owners
            .get(&response.source)
            .copied()
            .unwrap_or(response.source);
        self.live.remove(&(response.source, response.id));
        self.in_flight -= 1;
        if !self.trace {
            self.transactions.remove(&tx);
        }
        if let Some(code) = exit {
            self.sources
                .get_mut(&owner)
                .unwrap()
                .on_event(self.queue.now(), SourceEvent::Response(response));
            self.stopping = Some(StopReason::Exit(code));
        } else {
            self.notify(owner, SourceEvent::Response(response))?;
        }
        if self.caches.contains_key(&port) {
            self.release_cache(port, accepted_at)?;
        }
        Ok(())
    }
}

fn range_end(address: u64, size: usize) -> Result<u64, Fault> {
    let width = size.checked_sub(1).ok_or(Fault::ZeroSize)?;
    let width = u64::try_from(width).map_err(|_| Fault::AddressOverflow)?;
    address.checked_add(width).ok_or(Fault::AddressOverflow)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::Tick;
    use std::cell::RefCell;

    struct Countdown<'a> {
        name: &'static str,
        log: &'a RefCell<Vec<(&'static str, Tick)>>,
        remaining: usize,
    }

    impl PrivateComponent for Countdown<'_> {
        fn on_wake(&mut self, at: Tick) -> Result<Option<NonZeroU64>, String> {
            self.log.borrow_mut().push((self.name, at));
            self.remaining -= 1;
            Ok((self.remaining > 0).then(|| NonZeroU64::new(3).unwrap()))
        }
    }

    #[test]
    fn private_events_follow_named_order_and_hard_budgets() {
        for order in [["a", "b"], ["b", "a"]] {
            for (ticks, events, reason, count) in [
                (9, 10, StopReason::Idle, 4),
                (4, 10, StopReason::TickLimit, 2),
                (9, 3, StopReason::EventLimit, 3),
            ] {
                let log = RefCell::default();
                let mut system = System::new(vec![]).unwrap();
                for name in order {
                    system
                        .add_component(
                            name,
                            Tick(2),
                            Countdown {
                                name,
                                log: &log,
                                remaining: 2,
                            },
                        )
                        .unwrap();
                }
                let run = system.run(RunLimits { ticks, events }).unwrap();
                assert_eq!(run.stop, reason);
                assert_eq!(run.events, count);
                let expected = [
                    ("a", Tick(2)),
                    ("b", Tick(2)),
                    ("a", Tick(5)),
                    ("b", Tick(5)),
                ];
                assert_eq!(log.into_inner(), expected[..count as usize]);
            }
        }
    }
}
