use super::ram::RamTarget;
use super::store::RamStore;
use super::*;
use crate::clock::Tick;
use crate::sim::Queue;
pub use crate::sim::component::PrivateComponent;
use crate::sim::component::{Component, ComponentHandle, Components, Delivery, Wakeup};
use foldhash::HashMap;
use std::collections::{BTreeMap, BTreeSet, VecDeque};

#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
struct TargetStats {
    accepted: u64,
    rejected: u64,
    retries: u64,
    completed: u64,
    service_ticks: u64,
    completion_latency_ticks: u64,
}

struct Mounted<'a> {
    name: String,
    stats: TargetStats,
    end: u64,
    kind: MemoryKind,
    target: Box<dyn MemoryTarget + 'a>,
    ready: VecDeque<targets::Sender>,
    waiting: VecDeque<targets::Sender>,
    next_port: usize,
    arbitrate_scheduled: bool,
    scheduled_wakes: BTreeSet<Tick>,
}

#[derive(Default)]
struct Transfer {
    path: Vec<fabric::ReturnPath>,
    payload_ticks: u64,
}

struct TrackedTransaction {
    submitted_at: u64,
    invalidated: bool,
    record: Transaction,
    cache_receiver: Option<SourceId>,
}

impl TrackedTransaction {
    fn new(request: Request, at: u64, parent: Option<&Request>) -> Self {
        Self {
            submitted_at: at,
            invalidated: false,
            record: Transaction {
                parent_id: parent.map(|p| p.id),
                parent_source: parent.map(|p| p.source),
                merged_into: None,
                request,
                arrived_at: at,
                attempts: Vec::new(),
                retries: Vec::new(),
                accepted_at: None,
                completed_at: None,
                withdrawn_at: None,
                delivered_at: None,
                delivery_order: None,
                result: None,
            },
            cache_receiver: None,
        }
    }
}

struct TargetInFlight {
    base: u64,
    tx: usize,
    accepted_at: u64,
}

enum RegisteredSource<'a> {
    Generic(Box<dyn Source + 'a>),
    Cpu(Box<dyn CpuSource + 'a>),
}

impl<'a> RegisteredSource<'a> {
    fn as_source(&self) -> &dyn Source {
        match self {
            Self::Generic(source) => source.as_ref(),
            Self::Cpu(source) => source.as_ref(),
        }
    }

    fn as_source_mut(&mut self) -> &mut dyn Source {
        match self {
            Self::Generic(source) => source.as_mut(),
            Self::Cpu(source) => source.as_mut(),
        }
    }

    fn as_cpu(&self) -> Option<&dyn CpuSource> {
        match self {
            Self::Generic(_) => None,
            Self::Cpu(source) => Some(source.as_ref()),
        }
    }

    fn as_cpu_mut(&mut self) -> Option<&mut dyn CpuSource> {
        match self {
            Self::Generic(_) => None,
            Self::Cpu(source) => Some(source.as_mut()),
        }
    }
}

const COMPLETE: u8 = 0;
const RESPOND: u8 = 1;
const SOURCE: u8 = 2;
const ARBITRATE: u8 = 3;

#[derive(Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
enum TargetPhase {
    Timed,
    Admission,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DrainState {
    Running,
    NotificationQueued,
    Active,
}

mod cache_port;
mod checkpoint;
mod functional;
pub(crate) use checkpoint::SystemState;
mod instructions;
mod ports;
mod requests;
mod responses;
mod statistics;
mod targets;
mod transfer;
use cache_port::PortCache;
use fabric::Receiver;
use instructions::InstructionSync;

enum ModelEvent {
    Cache(cache_port::CacheEvent),
    Instruction(instructions::InstructionEvent),
}

impl ModelEvent {
    fn deliver(self, system: &mut System<'_>) -> Result<(), String> {
        match self {
            Self::Cache(event) => event.deliver(system),
            Self::Instruction(event) => event.deliver(system),
        }
    }
}

enum Event {
    Model(ModelEvent),
    HopGrant(usize),
    ResumeHop(fabric::Ingress, usize),
    Forward {
        hop: usize,
        tx: usize,
    },
    Return {
        hop: usize,
        tx: usize,
        entered: u64,
        exit: Option<u64>,
    },
    Receive {
        receiver: Receiver,
        tx: usize,
    },
    Deliver {
        tx: usize,
        exit: Option<u64>,
    },
    Private(Delivery),
    Wake(SourceId),
    Arrival(usize),
    Settle(usize, Tick),
    ResumeTarget(targets::Sender, usize),
    Arbitrate(u64),
    TargetWake {
        base: u64,
        phase: TargetPhase,
    },
    DrainNotify,
    TargetComplete {
        base: u64,
        id: TargetRequestId,
        completion: TargetCompletion,
    },
    FaultComplete {
        tx: usize,
        fault: Fault,
    },
    RouterResponse {
        tx: usize,
        exit: Option<u64>,
    },
    ResumeResponse {
        port: SourceId,
        tx: usize,
    },
    Respond {
        tx: usize,
        exit: Option<u64>,
    },
}

type AdmissionProbe<'a> = Box<dyn FnMut(Admission<'_>) + 'a>;

pub struct System<'a> {
    admission_probes: Vec<AdmissionProbe<'a>>,
    storage: StorageDomain,
    queue: Queue<Event>,
    components: Components<'a>,
    source_starts: BTreeMap<usize, (u64, SourceId)>,
    network: fabric::Network,
    arbiters: Vec<fabric::Arbiter>,
    transfers: BTreeMap<usize, Transfer>,
    transfer_layers: Vec<fabric::TransferLayers>,
    direct_stats: InterconnectStats,
    target_senders: BTreeMap<targets::Sender, targets::SendPort>,
    responses: BTreeMap<SourceId, fabric::Sender<Option<u64>>>,
    target_phase: usize,
    response_latency: u64,
    ports: ports::Ports,
    cpu_name: String,
    sources: BTreeMap<SourceId, RegisteredSource<'a>>,
    interrupt_waiters: BTreeSet<SourceId>,
    routes: BTreeMap<u64, Mounted<'a>>,
    in_target: HashMap<TargetRequestId, TargetInFlight>,
    transactions: HashMap<usize, TrackedTransaction>,
    caches: BTreeMap<SourceId, PortCache>,
    cache_senders: BTreeMap<SourceId, fabric::Sender>,
    completed_transfers: Vec<Transaction>,
    drain_budget: u64,
    region_start: Option<Layers>,
    region_layers: Vec<Layers>,
    trace: bool,
    next_tx: usize,
    deliveries: u64,
    stats: TransactionStats,
    traffic: BTreeMap<SourceId, statistics::Traffic>,
    live: BTreeMap<SourceId, BTreeMap<u64, usize>>,
    finished_inputs: BTreeSet<SourceId>,
    pending_arrivals: BTreeMap<usize, Option<Tick>>,
    suspended: BTreeSet<usize>,
    pending_input_wakes: u64,
    in_flight: usize,
    instruction_sync: Option<InstructionSync>,
    exit_latched: bool,
    stopping: Option<StopReason>,
    failure: Option<RunFailure>,
}

impl<'a> System<'a> {
    pub fn new(port_order: Vec<SourceId>) -> Result<Self, String> {
        let ports = ports::Ports::new(port_order)?;
        Ok(Self {
            storage: StorageDomain::monitored(),
            queue: Queue::new(),
            components: Components::default(),
            admission_probes: Vec::new(),
            source_starts: BTreeMap::new(),
            network: fabric::Network::default(),
            arbiters: Vec::new(),
            transfers: BTreeMap::new(),
            transfer_layers: Vec::new(),
            direct_stats: InterconnectStats::default(),
            target_senders: BTreeMap::new(),
            responses: BTreeMap::new(),
            target_phase: usize::from(ARBITRATE),
            response_latency: 0,
            traffic: ports
                .ids()
                .map(|id| (id, statistics::Traffic::default()))
                .collect(),
            ports,
            cpu_name: "cpu".into(),
            sources: BTreeMap::new(),
            interrupt_waiters: BTreeSet::new(),
            routes: BTreeMap::new(),
            in_target: HashMap::default(),
            transactions: HashMap::default(),
            caches: BTreeMap::new(),
            cache_senders: BTreeMap::new(),
            completed_transfers: Vec::new(),
            drain_budget: 1_000_000,
            region_start: None,
            region_layers: Vec::new(),
            trace: true,
            next_tx: 0,
            deliveries: 0,
            stats: TransactionStats::default(),
            live: BTreeMap::new(),
            finished_inputs: BTreeSet::new(),
            pending_arrivals: BTreeMap::new(),
            suspended: BTreeSet::new(),
            pending_input_wakes: 0,
            in_flight: 0,
            instruction_sync: None,
            exit_latched: false,
            stopping: None,
            failure: None,
        })
    }

    /// Response transit time across the board's shared router.
    pub fn with_response_latency(mut self, latency: Tick) -> Self {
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
        self.transfer_layers = network
            .hops
            .iter()
            .map(|_| fabric::TransferLayers::default())
            .collect();
        self.network = network;
        self
    }

    pub fn with_drain_budget(mut self, events: u64) -> Self {
        self.drain_budget = events;
        self
    }

    pub fn observe_admissions(&mut self, probe: impl FnMut(Admission<'_>) + 'a) {
        self.admission_probes.push(Box::new(probe));
    }

    pub fn with_trace(mut self, trace: bool) -> Self {
        self.trace = trace;
        self
    }

    pub fn add_component(
        &mut self,
        name: &str,
        first: Tick,
        component: impl PrivateComponent + 'a,
    ) -> Result<(), String> {
        self.register_component(name, Wakeup(first, component))
            .map(|_| ())
    }

    pub fn register_component<C: Component + 'a>(
        &mut self,
        name: &str,
        component: C,
    ) -> Result<ComponentHandle<C::Event>, String> {
        self.components.insert(name, component)
    }

    pub fn schedule_component<E: 'static>(
        &mut self,
        handle: &ComponentHandle<E>,
        at: Tick,
        event: E,
    ) -> Result<(), String> {
        let delivery = self.components.address(handle, event)?;
        self.schedule_wake(at, Event::Private(delivery))
    }

    pub fn set_request_window(
        &mut self,
        port: SourceId,
        capacity: std::num::NonZeroUsize,
    ) -> Result<(), String> {
        self.ports.set_window(port, capacity)
    }

    fn register_source(
        &mut self,
        id: SourceId,
        first_at: u64,
        source: RegisteredSource<'a>,
    ) -> Result<(), String> {
        if self.sources.contains_key(&id) {
            return Err(format!("source {id} is already registered"));
        }
        let rank = self
            .ports
            .register(id, source.as_source().request_window())?;
        self.source_starts.insert(rank, (first_at, id));
        self.sources.insert(id, source);
        Ok(())
    }

    pub fn add_source(
        &mut self,
        id: SourceId,
        first_at: u64,
        source: impl Source + 'a,
    ) -> Result<(), String> {
        self.register_source(id, first_at, RegisteredSource::Generic(Box::new(source)))
    }

    pub fn add_cpu_source(
        &mut self,
        id: SourceId,
        first_at: u64,
        source: impl CpuSource + 'a,
    ) -> Result<(), String> {
        self.register_source(id, first_at, RegisteredSource::Cpu(Box::new(source)))
    }

    pub fn bind_output(
        &mut self,
        owner: SourceId,
        index: usize,
        port: SourceId,
    ) -> Result<(), String> {
        if !self.sources.contains_key(&owner)
            || self.sources.contains_key(&port)
            || self.caches.contains_key(&port)
        {
            return Err(format!("invalid output {owner}.{index} for port {port}"));
        }
        self.ports.bind(owner, index, port)
    }

    pub fn set_input_clock(
        &mut self,
        owner: SourceId,
        clock: crate::clock::CpuClock,
    ) -> Result<(), String> {
        if !self.sources.contains_key(&owner) {
            return Err(format!("unknown source {owner}"));
        }
        self.ports.set_clock(owner, clock);
        Ok(())
    }

    pub fn mount(&mut self, mount: impl Into<MemoryMount<'a>>) -> Result<(), String> {
        let mount = mount.into();
        let kind = mount.kind();
        match mount {
            MemoryMount::Configured(MemoryConfig::Route(Route { base, target })) => {
                let bandwidth = match target {
                    Target::FixedRam { bandwidth, .. } => bandwidth,
                    _ => None,
                };
                let (size, latency, capacities, bank_bytes, issue_interval) = match target {
                    #[cfg(feature = "ramulator")]
                    Target::Ramulator {
                        size_bytes,
                        ticks_per_second,
                        preset,
                    } => {
                        let end = self.route_end(base, size_bytes)?;
                        let target = ramulator::RamulatorTarget::new(
                            preset,
                            ticks_per_second,
                            size_bytes,
                            self.storage.clone(),
                        )?;
                        return self.install(base, end, kind, Box::new(target));
                    }
                    Target::FixedRam {
                        size_bytes,
                        latency,
                        capacity,
                        issue_interval,
                        ..
                    } if capacity > 0 => {
                        (size_bytes, latency, vec![capacity], None, issue_interval.0)
                    }
                    Target::BankedRam {
                        size_bytes,
                        latency,
                        bank_bytes,
                    } if bank_bytes > 0 && bank_bytes < size_bytes => {
                        (size_bytes, latency, vec![1, 1], Some(bank_bytes), 0)
                    }
                    Target::ExitMmio { width, latency } if matches!(width, 1 | 2 | 4 | 8) => {
                        (width, latency, vec![1], None, 0)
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
                    #[cfg(feature = "ramulator")]
                    Target::Ramulator { .. } => unreachable!(),
                    Target::ExitMmio { .. } => Box::new(FixedTarget::new(
                        &capacities,
                        ExitRegister {
                            width: size,
                            latency,
                        },
                    )?),
                    Target::FixedRam { .. } | Target::BankedRam { .. } => {
                        let store = RamStore::new(size, self.storage.clone())?;
                        Box::new(
                            RamTarget::new(&capacities, store, bank_bytes, latency)?
                                .with_pacing(Tick(issue_interval), bandwidth)?,
                        )
                    }
                };
                self.install(base, end, kind, target)
            }
            MemoryMount::Configured(MemoryConfig::NativeDram { config, settings }) => {
                let snapshot = config.snapshot();
                let base = snapshot.aperture_start.0;
                let span = snapshot.aperture_end.0 - base;
                let size = usize::try_from(span)
                    .map_err(|_| format!("DRAM aperture of {span} bytes is too large"))?;
                let end = self.route_end(base, size)?;
                let target =
                    RamTarget::native(config, settings, self.queue.now(), self.storage.clone())?;
                self.install(base, end, kind, Box::new(target))
            }
            MemoryMount::Device {
                base,
                size_bytes,
                target,
            } => {
                let end = self.route_end(base.0, size_bytes)?;
                self.install(base.0, end, kind, target)
            }
        }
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

    fn install(
        &mut self,
        base: u64,
        end: u64,
        kind: MemoryKind,
        target: Box<dyn MemoryTarget + 'a>,
    ) -> Result<(), String> {
        let mut mounted = Mounted {
            name: format!("{base:#x}"),
            stats: TargetStats::default(),
            end,
            kind,
            target,
            ready: VecDeque::new(),
            waiting: VecDeque::new(),
            next_port: 0,
            arbitrate_scheduled: false,
            scheduled_wakes: BTreeSet::new(),
        };
        let mut ctx = TargetContext::new(self.queue.now());
        mounted.target.start(&mut ctx)?;
        if !ctx.completions.is_empty() {
            return Err(format!(
                "target at {base:#x} completed requests before startup registration"
            ));
        }
        if let Some(at) = ctx.next_wake {
            mounted.schedule_wake(
                &mut self.queue,
                base,
                at,
                TargetPhase::Timed,
                self.target_phase,
            )?;
        }
        self.routes.insert(base, mounted);
        Ok(())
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

    fn schedule_wake(&mut self, at: Tick, event: Event) -> Result<(), String> {
        Self::enqueue_wake(&mut self.queue, &mut self.pending_input_wakes, at, event)
    }

    fn enqueue_wake(
        queue: &mut Queue<Event>,
        pending: &mut u64,
        at: Tick,
        event: Event,
    ) -> Result<(), String> {
        let pending_input_wakes = pending
            .checked_add(1)
            .ok_or("pending input wake counter overflow")?;
        queue.schedule(at, SOURCE, event)?;
        *pending = pending_input_wakes;
        Ok(())
    }

    pub fn run(self, limits: RunLimits) -> Result<RunResult, String> {
        self.run_with_pauses(limits, |_, _| Ok(None))
    }

    pub fn run_with_pauses(
        self,
        limits: RunLimits,
        mut pause: impl FnMut(u64, Tick) -> Result<Option<RunLimits>, String>,
    ) -> Result<RunResult, String> {
        self.run_controlled(limits, None, |events, tick, _| pause(events, tick))
    }

    pub(crate) fn run_controlled(
        mut self,
        mut limits: RunLimits,
        restored: Option<SystemState>,
        mut pause: impl FnMut(u64, Tick, &mut Self) -> Result<Option<RunLimits>, String>,
    ) -> Result<RunResult, String> {
        self.components.init()?;
        let fresh = restored.is_none();
        let (mut events, mut tick) = if let Some(state) = restored {
            let position = (state.events, state.tick.0);
            limits.events = limits.events.saturating_add(state.events);
            self.restore(state)?;
            position
        } else {
            (0, self.queue.now().0)
        };
        if let Some(id) = self.ports.ids().find(|id| {
            !self.sources.contains_key(&self.ports.owner(*id)) && !self.caches.contains_key(id)
        }) {
            return Err(format!("request port for source {id} is unbound"));
        }
        for (_, (first, id)) in std::mem::take(&mut self.source_starts) {
            self.schedule_wake(Tick(first), Event::Wake(id))?;
        }
        if fresh {
            self.components.start(self.queue.now(), |at, event| {
                Self::enqueue_wake(
                    &mut self.queue,
                    &mut self.pending_input_wakes,
                    at,
                    Event::Private(event),
                )
            })?;
        }

        let mut measurement_end = None;
        let mut drain_start = 0;
        let mut drain = DrainState::Running;
        let mut measured_layers = None;
        let stop = 'running: loop {
            self.discard_obsolete_requests();
            if self
                .instruction_sync
                .as_ref()
                .is_some_and(|sync| !sync.scheduled)
            {
                self.advance_instruction_sync()?;
            }
            if self.stopping.is_some() && measurement_end.is_none() {
                measurement_end = Some(tick);
                drain_start = events;
                measured_layers = Some(self.snapshot(tick)?);
                for source in self.sources.values_mut() {
                    source.as_source_mut().on_stop();
                }
                let waiting: Vec<_> = self
                    .live
                    .iter()
                    .flat_map(|(port, requests)| {
                        requests.iter().map(move |(id, tx)| ((*port, *id), tx))
                    })
                    .filter(|((port, id), tx)| {
                        self.transactions[tx].record.accepted_at.is_none()
                            && self.transactions[tx].record.request.initiator.is_some()
                            && !self.buffered_request(*port, *id)
                    })
                    .map(|(key, _)| key)
                    .collect();
                for (port, id) in waiting {
                    self.withdraw(port, id)?;
                }
            }
            if self.failure.is_some() {
                break self.stopping.take().unwrap_or(StopReason::SimulationError);
            }
            if self.stopping.is_some() {
                let mut writes = Vec::new();
                for (&owner, source) in &mut self.sources {
                    if let Some(SourceAction::Send {
                        id,
                        address,
                        operation,
                        at,
                    }) = source.as_cpu_mut().and_then(|cpu| cpu.drain_store(tick))
                    {
                        writes.push((owner, id, address, operation, at));
                    }
                }
                for (owner, id, address, operation, at) in writes {
                    self.send_request(
                        owner,
                        at.max(tick.checked_add(1).ok_or("store drain tick overflow")?),
                        id,
                        address,
                        operation,
                    )?;
                }
            }
            let next_interrupt = if !self.interrupt_waiters.is_empty() && self.stopping.is_none() {
                self.interrupt_waiters
                    .iter()
                    .filter_map(|id| {
                        Some((self.sources[id].as_cpu()?.next_interrupt_wake(tick)?, *id))
                    })
                    .min()
            } else {
                None
            };
            if let Some((InterruptWake::At(deadline), id)) = next_interrupt
                && self.queue.next_tick().is_none_or(|next| deadline <= next)
            {
                self.interrupt_waiters.remove(&id);
                self.schedule_wake(deadline, Event::Wake(id))?;
            }
            if self.stopping.is_some()
                || (self.pending_input_wakes == 0 && self.pending_arrivals.is_empty())
            {
                let target_waiters = !self.target_senders.is_empty();
                let source_pending = self
                    .sources
                    .values()
                    .any(|source| source.as_source().has_pending_work());
                let scheduled_target_wakes: usize = self
                    .routes
                    .values()
                    .map(|route| route.scheduled_wakes.len())
                    .sum();
                let active_queue_events = self.queue.len().saturating_sub(scheduled_target_wakes);
                let finished_inputs = self.stopping.is_none()
                    && !self.sources.is_empty()
                    && self.sources.iter().all(|(owner, source)| {
                        self.finished_inputs.contains(owner)
                            || (source.as_source().is_reactive()
                                && !source.as_source().has_pending_work()
                                && self.routes.values().all(|route| {
                                    route.kind != MemoryKind::Device
                                        || (route.ready.is_empty()
                                            && route.waiting.is_empty()
                                            && route.target.pending_work() == 0)
                                }))
                    })
                    && self.instruction_sync.is_none();
                let natural_exhaustion = self.stopping.is_none()
                    && active_queue_events == 0
                    && self.in_flight == 0
                    && !target_waiters
                    && !source_pending
                    && self.instruction_sync.is_none()
                    && next_interrupt.is_none()
                    && self.live.values().all(BTreeMap::is_empty);
                let target_pending: usize = self
                    .routes
                    .values()
                    .map(|route| route.target.pending_work())
                    .sum();
                let clean = self.in_flight == 0
                    && target_pending == 0
                    && !target_waiters
                    && !source_pending
                    && self.instruction_sync.is_none()
                    && self.live.iter().all(|(port, live)| {
                        live.keys().all(|id| !self.buffered_request(*port, *id))
                    })
                    && (self.stopping.is_some() || self.live.values().all(BTreeMap::is_empty));
                if matches!(drain, DrainState::Running)
                    && (self.stopping.is_some() || natural_exhaustion || finished_inputs)
                {
                    if clean {
                        break self.stopping.take().unwrap_or(StopReason::Idle);
                    }
                    let notify_at = self
                        .queue
                        .now()
                        .0
                        .checked_add(1)
                        .ok_or("drain notification tick overflow")?;
                    self.queue
                        .schedule(Tick(notify_at), COMPLETE, Event::DrainNotify)?;
                    drain = DrainState::NotificationQueued;
                } else if matches!(drain, DrainState::Active) && clean {
                    break self.stopping.take().unwrap_or(StopReason::Idle);
                }
            }
            if self.stopping.is_some() && events - drain_start >= self.drain_budget {
                break self.stopping.take().unwrap();
            }
            if self.queue.is_empty() && next_interrupt.is_none() {
                break self.stopping.take().unwrap_or(StopReason::Idle);
            }
            while events == limits.events
                || self
                    .queue
                    .next_tick()
                    .is_none_or(|next| next.0 > limits.ticks)
            {
                if self.queue.is_empty() && limits.ticks == u64::MAX && events < limits.events {
                    return Err("interrupt wake tick overflow".into());
                }
                let event_limit = events == limits.events;
                let boundary = if event_limit { tick } else { limits.ticks };
                let Some(budget) = pause(events, Tick(boundary), &mut self)? else {
                    tick = boundary;
                    let reason = if event_limit {
                        StopReason::EventLimit
                    } else {
                        StopReason::TickLimit
                    };
                    break 'running self.stopping.take().unwrap_or(reason);
                };
                if budget.ticks < boundary {
                    return Err("cannot resume before pause tick".into());
                }
                limits = RunLimits {
                    events: events.saturating_add(budget.events),
                    ticks: budget.ticks,
                };
                tick = boundary;
            }
            let (Tick(at), event) = self.queue.pop().unwrap();
            tick = at;
            events += 1;
            if matches!(event, Event::Wake(_) | Event::Private(_)) {
                self.pending_input_wakes = self
                    .pending_input_wakes
                    .checked_sub(1)
                    .ok_or("pending input wake counter underflow")?;
            }
            match event {
                Event::Receive { receiver, tx } => self.dispatch(receiver, tx)?,
                Event::Deliver { tx, exit } => self.schedule_delivery(at, tx, exit)?,
                Event::Model(event) => event.deliver(&mut self)?,
                Event::HopGrant(hop) => self.grant_hop(hop)?,
                Event::ResumeHop(input, tx) => {
                    if self.arbiters[input.hop].resume(input.rank, tx) {
                        self.schedule_hop(input.hop)?;
                    }
                }
                Event::Forward { hop, tx } => self.forward(hop, tx)?,
                Event::Return {
                    hop,
                    tx,
                    entered,
                    exit,
                } => {
                    self.arbiters[hop].stats.record_response(
                        at - entered,
                        self.transactions[&tx].record.response_bytes(),
                    )?;
                    self.release_hop(hop)?;
                    self.return_response(tx, exit)?;
                }
                Event::TargetWake { base, phase } => self.target_wake(base, phase)?,
                Event::DrainNotify => {
                    if !matches!(drain, DrainState::NotificationQueued) {
                        return Err("drain notification without a queued lifecycle".into());
                    }
                    self.begin_drain_targets(self.queue.now())?;
                    drain = DrainState::Active;
                }
                Event::TargetComplete {
                    base,
                    id,
                    completion,
                } => self.complete_target(base, id, completion)?,
                Event::FaultComplete { tx, fault } => self.complete_fault(tx, fault)?,
                Event::RouterResponse { tx, exit } => self.direct_response(at, tx, exit)?,
                Event::Respond { tx, exit } => self.offer_response(tx, exit)?,
                Event::ResumeResponse { port, tx } => self.resume_response(port, tx)?,
                Event::Private(_) | Event::Wake(_) if self.stopping.is_some() => {}
                Event::Private(event) => {
                    self.components.deliver(event, Tick(at), |at, event| {
                        Self::enqueue_wake(
                            &mut self.queue,
                            &mut self.pending_input_wakes,
                            at,
                            Event::Private(event),
                        )
                    })?
                }
                Event::Wake(id) => self.notify(id, SourceEvent::Wake)?,
                Event::Arrival(request) => self.arrive(request)?,
                Event::Settle(tx, due) => self.settle(tx, due)?,
                Event::ResumeTarget(sender, tx) => self.resume_target(sender, tx)?,
                Event::Arbitrate(base) => self.arbitrate(base)?,
            }
            let mut withdrawals = Vec::new();
            self.storage
                .drain_invalidations(|initiator, address, size| {
                    for (&id, source) in &mut self.sources {
                        if Some(id) != initiator
                            && let Some(cpu) = source.as_cpu_mut()
                        {
                            cpu.on_invalidation(Tick(at), address, size);
                            cpu.drain_withdrawals(Tick(at), &mut |request, due| {
                                withdrawals.push((id, request, due))
                            });
                        }
                    }
                });
            for (owner, request, due) in withdrawals {
                self.invalidate(owner, request, due)?;
            }
        };
        let buffered = self
            .sources
            .values()
            .map(|s| s.as_cpu().map_or(0, |cpu| cpu.buffered_writes().0))
            .sum::<usize>();
        let live_other = self
            .live
            .iter()
            .map(|(port, live)| {
                live.keys()
                    .filter(|id| !self.buffered_request(*port, **id))
                    .count()
            })
            .sum::<usize>();
        let target_pending: usize = self
            .routes
            .values()
            .map(|route| route.target.pending_work())
            .sum();
        let source_pending = self
            .sources
            .values()
            .any(|source| source.as_source().has_pending_work());
        let extra_target_pending = target_pending.saturating_sub(self.in_target.len());
        let extra_source_pending = usize::from(source_pending && live_other == 0 && buffered == 0);
        let outstanding = buffered
            + live_other
            + extra_target_pending
            + extra_source_pending
            + usize::from(self.instruction_sync.is_some());
        let drain_complete = outstanding == 0
            && self.in_flight == 0
            && target_pending == 0
            && !source_pending
            && !matches!(stop, StopReason::TickLimit | StopReason::EventLimit);
        let mut observations = BTreeMap::new();
        if buffered > 0
            || (drain_complete && matches!(stop, StopReason::Idle | StopReason::Exit(0)))
        {
            for (id, cache) in &self.caches {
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
                        self.sources
                            .values()
                            .find_map(|s| s.as_cpu().and_then(|cpu| cpu.buffered_byte(address)))
                            .or_else(|| {
                                self.network
                                    .observation_paths
                                    .get(id)
                                    .into_iter()
                                    .flatten()
                                    .find_map(|id| self.caches[id].model.observe(address))
                            })
                            .unwrap_or(backing),
                    ));
                }
                observations.insert(cache.name.clone(), bytes);
            }
        }
        let layers = match measured_layers {
            Some(layers) => layers,
            None => self.snapshot(tick)?,
        };
        let mut transport_totals = Layers::new();
        self.snapshot_ports(&mut transport_totals);
        if drain_complete {
            for traffic in self.traffic.values() {
                traffic.validate()?;
            }
        }
        for cache in self.caches.values_mut() {
            if let Some(since) = cache.busy_since {
                cache.model.stats.occupied_ticks += tick - since;
            }
        }
        let mut transactions: Vec<_> = self
            .transactions
            .into_iter()
            .map(|(id, tracked)| (id, tracked.record))
            .collect();
        transactions.sort_unstable_by_key(|(id, _)| *id);
        Ok(RunResult {
            failure: self.failure,
            layers,
            transport_totals,
            region_layers: self.region_layers,
            measurement_end: measurement_end.unwrap_or(tick),
            drain_complete,
            outstanding,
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
                .chain(self.network.direct.map(|name| (name, self.direct_stats)))
                .collect(),
            stop,
            tick,
            events,
            stats: self.stats,
            transactions: transactions
                .into_iter()
                .map(|(_, transaction)| transaction)
                .collect(),
            cache_transfers: self.completed_transfers,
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

    fn check_target_access(&self, base: u64, request: &Request) -> Result<(), Fault> {
        let route = &self.routes[&base];
        if matches!(
            request.operation,
            Operation::Atomic { .. } | Operation::CompareExchange { .. } | Operation::PageTableRead
        ) && !route.kind.supports_atomics()
        {
            return Err(Fault::InvalidMmioAccess);
        }
        let offset = (request.address.0 - base) as usize;
        route.target.validate(offset, request)
    }

    pub(crate) fn name_cpu(&mut self, name: &str) {
        self.cpu_name = name.into();
    }

    pub(crate) fn name_target(&mut self, base: u64, name: &str) {
        self.routes.get_mut(&base).expect("registered target").name = name.into();
    }

    fn snapshot(&self, at: u64) -> Result<Layers, String> {
        let mut layers = Layers::new();
        self.components.snapshot(&mut layers);
        self.snapshot_ports(&mut layers);
        for source in self.sources.values() {
            let Some(cpu) = source.as_cpu() else {
                continue;
            };
            let counts = cpu.cpu_counters(at)?;
            if !counts.is_empty() {
                layers.insert(format!("cpu/{}", self.cpu_name), counts);
            }
        }
        let mut transactions = counters(&self.stats);
        transactions.extend(counters(&self.storage.counters()));
        layers.insert("transactions".into(), transactions);
        for cache in self.caches.values() {
            let mut counts = counters(&cache.model.stats);
            if let Some(start) = cache.busy_since {
                *counts.get_mut("occupied_ticks").unwrap() += at - start;
            }
            layers.insert(format!("cache/{}", cache.name), counts);
        }
        if let Some(name) = &self.network.direct {
            let mut counts = counters(&self.direct_stats);
            counts.remove("peak_occupied");
            layers.insert(format!("interconnect/{name}"), counts);
        }
        for (hop, arbiter) in self.network.hops.iter().zip(&self.arbiters) {
            let mut counts = counters(&arbiter.stats);
            counts.remove("peak_occupied");
            layers.insert(format!("interconnect/{}", hop.name), counts);
        }
        for target in self.routes.values() {
            layers.insert(format!("target/{}", target.name), counters(&target.stats));
            if let Some(stats) = target.target.native_dram_statistics() {
                layers.insert(format!("native_dram/{}", target.name), counters(stats));
            }
            if let Some(counts) = target.target.dram_counters() {
                layers.insert(format!("dram/{}", target.name), counts);
            }
        }
        Ok(layers)
    }

    fn notify(&mut self, id: SourceId, event: SourceEvent) -> Result<(), String> {
        let responding = matches!(event, SourceEvent::Response(_));
        let actions = self
            .sources
            .get_mut(&id)
            .unwrap()
            .as_source_mut()
            .on_event(self.queue.now().0, event);
        if let Some((begin, cpu)) = self
            .sources
            .get_mut(&id)
            .unwrap()
            .as_cpu_mut()
            .and_then(|cpu| cpu.take_roi_boundary())
        {
            let mut snapshot = self.snapshot(self.queue.now().0)?;
            if !cpu.is_empty() {
                snapshot.insert(format!("cpu/{}", self.cpu_name), cpu);
            }
            if begin {
                if self.region_start.replace(snapshot).is_some() {
                    return Err("nested ROI begin".into());
                }
            } else {
                let start = self.region_start.take().ok_or("ROI end without begin")?;
                for (layer, counts) in &mut snapshot {
                    let Some(previous) = start.get(layer) else {
                        continue;
                    };
                    for (name, value) in counts {
                        if layer.starts_with("port/")
                            && let Some(base) = name.strip_suffix("_begin")
                        {
                            *value = previous[&format!("{base}_end")];
                        } else if !layer.starts_with("port/") || !name.ends_with("_end") {
                            let before = previous.get(name).copied().unwrap_or(0);
                            *value = value
                                .checked_sub(before)
                                .ok_or_else(|| format!("ROI counter decreased: {layer}/{name}"))?;
                        }
                    }
                }
                self.region_layers.push(snapshot);
            }
        }
        for action in actions {
            if self.stopping.is_some() && !matches!(action, SourceAction::WriteFailure { .. }) {
                continue;
            }
            if matches!(
                action,
                SourceAction::Send { .. } | SourceAction::SynchronizeInstructions { .. }
            ) && self.finished_inputs.contains(&id)
            {
                return Err(format!("source {id} produced input after FinishInput"));
            }
            match action {
                SourceAction::SynchronizeInstructions { id: request } => {
                    if self
                        .instruction_sync
                        .replace(InstructionSync::new(
                            id,
                            request,
                            &self.network.ordered_caches(self.caches.keys().copied())?,
                        ))
                        .is_some()
                    {
                        return Err("overlapping instruction synchronization".into());
                    }
                }
                SourceAction::Send {
                    at,
                    id: tx,
                    address,
                    operation,
                } => {
                    self.send_request(id, at, tx, address, operation)?;
                }
                SourceAction::Withdraw {
                    id: request,
                    output,
                } => {
                    let port = self
                        .ports
                        .resolve(id, output)
                        .ok_or("unbound withdrawal output")?;
                    self.withdraw(port, request)?;
                }
                SourceAction::WithdrawIfPending { id: request } => {
                    self.invalidate(id, request, self.queue.now())?;
                }
                SourceAction::WithdrawAt { id: request, at } => {
                    self.invalidate(id, request, at)?;
                }
                SourceAction::CancelPending => self.cancel_pending(id)?,
                SourceAction::WaitForInterrupt => {
                    self.interrupt_waiters.insert(id);
                }
                SourceAction::ClearReservation => self.storage.clear(id),
                SourceAction::WakeAt(at) => {
                    if at < self.queue.now().0 || (at == self.queue.now().0 && !responding) {
                        return Err("source wake must advance time".into());
                    }
                    self.schedule_wake(Tick(at), Event::Wake(id))?;
                }
                SourceAction::FinishInput => {
                    self.finished_inputs.insert(id);
                }
                SourceAction::WriteFailure {
                    id: request,
                    address,
                    reason,
                } => {
                    self.failure = Some(RunFailure {
                        component: "cpu_store_buffer".into(),
                        source: id,
                        id: request,
                        address,
                        writeback_address: None,
                        message: reason,
                    });
                    self.stopping.get_or_insert(StopReason::SimulationError);
                    break;
                }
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

    fn issue(&mut self, tx: usize) -> Result<(), String> {
        let port = self.transactions[&tx].record.request.source;
        if let Some(&receiver) = self.network.entries.get(&port) {
            self.dispatch(receiver, tx)
        } else {
            let request = &self.transactions[&tx].record.request;
            let base = self.route(request.address.0, request.operation.size());
            self.enqueue_target(tx, base)
        }
    }

    fn take_request_delay(&mut self, tx: usize) -> u64 {
        self.transfers
            .get_mut(&tx)
            .map_or(0, |t| std::mem::take(&mut t.payload_ticks))
    }

    fn dispatch(&mut self, receiver: Receiver, tx: usize) -> Result<(), String> {
        if !matches!(receiver, Receiver::Router(_))
            && let Some(delay) = NonZeroU64::new(self.take_request_delay(tx))
        {
            return self.queue.schedule_after(
                Tick(delay.get()),
                ARBITRATE,
                Event::Receive { receiver, tx },
            );
        }
        let request = &self.transactions[&tx].record.request;
        match receiver {
            Receiver::Router(input) => self.offer(input, tx),
            Receiver::Cache(id) => self.offer_cache(tx, id),
            Receiver::DirectRouter | Receiver::Target(_) => {
                let target = self
                    .route(request.address.0, request.operation.size())
                    .and_then(|base| {
                        let connected = match receiver {
                            Receiver::Target(target) => target == base,
                            _ => self.network.direct_targets.contains(&base),
                        };
                        connected.then_some(base).ok_or(Fault::Unmapped)
                    });
                self.enqueue_target(tx, target)
            }
        }
    }

    fn accept_fault(&mut self, tx: usize, fault: Fault, retry: bool) -> Result<(), String> {
        self.take_request_delay(tx);
        let at = self.queue.now().0;
        let complete_at = at
            .checked_add(1)
            .ok_or_else(|| format!("completion tick overflow at {at}"))?;
        self.queue.schedule(
            Tick(complete_at),
            COMPLETE,
            Event::FaultComplete { tx, fault },
        )?;
        self.record_admission(tx, TargetSend::Fault(fault), retry);
        Ok(())
    }

    fn complete_fault(&mut self, tx: usize, fault: Fault) -> Result<(), String> {
        self.finish_completion(tx, ResponseResult::Fault(fault), None)
    }

    fn finish_completion(
        &mut self,
        tx: usize,
        result: ResponseResult,
        exit: Option<u64>,
    ) -> Result<(), String> {
        let at = self.queue.now().0;
        self.record_completion(tx);
        let record = &mut self
            .transactions
            .get_mut(&tx)
            .expect("live transaction")
            .record;
        record.result = Some(result);
        if self.transfers.contains_key(&tx) {
            self.return_response(tx, exit)?;
        } else if self.response_latency == 0
            || matches!(
                self.network.entries.get(&record.request.source),
                Some(Receiver::Target(_))
            )
        {
            self.direct_response(at, tx, exit)?;
        } else {
            self.queue.schedule_after(
                Tick(self.response_latency),
                RESPOND,
                Event::RouterResponse { tx, exit },
            )?;
        }
        Ok(())
    }

    fn direct_response(&mut self, at: u64, tx: usize, exit: Option<u64>) -> Result<(), String> {
        if self
            .network
            .enters_direct_router(self.transactions[&tx].record.request.source)
        {
            let record = &self.transactions[&tx].record;
            self.direct_stats
                .record_response(at - record.arrived_at, record.response_bytes())?;
        }
        self.schedule_delivery(at, tx, exit)
    }

    fn schedule_delivery(&mut self, at: u64, tx: usize, exit: Option<u64>) -> Result<(), String> {
        if let Some(transfer) = self.transfers.remove(&tx)
            && transfer.payload_ticks > 0
        {
            return self.queue.schedule_after(
                Tick(transfer.payload_ticks),
                RESPOND,
                Event::Deliver { tx, exit },
            );
        }
        let port = self.transactions[&tx].record.request.source;
        if self
            .instruction_sync
            .as_ref()
            .is_some_and(|s| s.write == Some(tx))
        {
            return self.finish_instruction_write(tx);
        }
        if self.receive_transfer(port, tx, exit)? {
            return Ok(());
        }
        let delivery = if let Some(clock) = self.ports.clock(port) {
            clock
                .edge_at_or_after(Tick(at))
                .ok_or("response edge tick overflow")?
                .0
        } else {
            at
        };
        self.queue
            .schedule(Tick(delivery), RESPOND, Event::Respond { tx, exit })
    }

    fn finish_live(&mut self, port: SourceId, id: u64) {
        self.live.get_mut(&port).unwrap().remove(&id);
        self.in_flight -= 1;
    }
}

fn range_end(address: u64, size: usize) -> Result<u64, Fault> {
    super::access::AccessSpan::new(PhysicalAddress(address), size).map(|span| span.last.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use Tick;
    use std::cell::RefCell;

    #[test]
    fn only_the_first_hop_reports_admission_to_the_source() {
        #[derive(Default)]
        struct Reader {
            admissions: Vec<(Tick, u64, TargetSend)>,
            cleanup: Option<Tick>,
            withdrawn: Vec<(Tick, u64)>,
        }
        impl Source for Reader {
            fn request_window(&self) -> std::num::NonZeroUsize {
                2.try_into().unwrap()
            }
            fn on_admission(&mut self, at: Tick, request: &Request, outcome: TargetSend) {
                self.admissions.push((at, request.id, outcome));
            }
            fn on_withdraw(&mut self, at: Tick, id: u64) {
                self.withdrawn.push((at, id));
            }
            fn on_event(&mut self, at: u64, event: SourceEvent) -> Vec<SourceAction> {
                if !matches!(event, SourceEvent::Wake) {
                    return Vec::new();
                }
                (0..2)
                    .map(|id| SourceAction::Send {
                        at,
                        id,
                        address: PhysicalAddress(id * 4),
                        operation: Operation::Read { size: 1 },
                    })
                    .chain(
                        self.cleanup
                            .map(|at| SourceAction::WithdrawAt { id: 1, at }),
                    )
                    .collect()
            }
        }
        for cleanup in [None, Some(Tick(0)), Some(Tick(20))] {
            for (capacity, period, accepted) in [
                (None, 1, 11),
                (Some(1), 1, 13),
                (Some(2), 1, 0),
                (None, 4, 12),
                (Some(1), 4, 16),
                (Some(2), 4, 0),
            ] {
                let mut reader = Reader {
                    cleanup,
                    ..Reader::default()
                };
                let mut network = fabric::Network::default();
                let cache = Receiver::Cache(1);
                let first = if let Some(capacity) = capacity {
                    network.hops.push(fabric::Hop {
                        name: "bus".into(),
                        depth: 0,
                        capacity,
                        bandwidth: None,
                        forward: 1,
                        response: 1,
                        offer_limits: vec![2],
                        links: vec![fabric::Link {
                            range: 0..8,
                            receiver: cache,
                        }],
                    });
                    Receiver::Router(fabric::Ingress { hop: 0, rank: 0 })
                } else {
                    cache
                };
                network.entries.insert(0, first);
                let mut system = System::new(vec![0, 1]).unwrap().with_network(network);
                system.add_source(0, 0, &mut reader).unwrap();
                system
                    .set_input_clock(0, crate::clock::CpuClock::new(Tick(period)).unwrap())
                    .unwrap();
                let config = serde_json::from_value(serde_json::json!({
                    "read_only":false,"start":0,"size_bytes":8,"line_bytes":4,"sets":2,
                    "lookup_latency":1,"response_latency":0,"bypass_latency":0,"install_latency":0,
                    "observe":[],"demand_slots":1,"next_line_prefetch":false
                }))
                .unwrap();
                system.add_cache(1, "data".into(), config, 2).unwrap();
                system
                    .mount(Route {
                        base: 0,
                        target: Target::FixedRam {
                            bandwidth: None,
                            issue_interval: Tick(0),
                            size_bytes: 8,
                            latency: 10,
                            capacity: 1,
                        },
                    })
                    .unwrap();
                let run = system
                    .run(RunLimits {
                        events: 100,
                        ticks: 100,
                    })
                    .unwrap();
                assert!(run.drain_complete);
                if let Some(due) = cleanup
                    && accepted != 0
                {
                    assert_eq!(
                        reader.admissions,
                        [
                            (Tick(0), 0, TargetSend::Accepted),
                            (Tick(0), 1, TargetSend::Rejected)
                        ]
                    );
                    assert_eq!(reader.withdrawn, [(due, 1)]);
                    assert_eq!(run.transactions[1].withdrawn_at, Some(due.0));
                    assert_eq!(run.stats.retries, 0);
                    assert_eq!(run.cache_transfers.len(), 1);
                    continue;
                }
                assert!(reader.withdrawn.is_empty());
                assert_eq!(run.stats.accepted, 2);
                assert_eq!(
                    run.stats.rejected, 1,
                    "capacity {capacity:?} period {period} {:?}",
                    run.transactions
                );
                assert_eq!(run.stats.retries, 1);
                assert_eq!(run.cache_transfers.len(), 2);
                let mut expected = vec![(Tick(0), 0, TargetSend::Accepted)];
                if accepted != 0 {
                    expected.push((Tick(0), 1, TargetSend::Rejected));
                }
                expected.push((Tick(accepted), 1, TargetSend::Accepted));
                assert_eq!(reader.admissions, expected, "capacity {capacity:?}");
                assert_eq!(run.transactions[1].accepted_at, Some(accepted));
            }
        }
    }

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

    fn pending_read_response(network: fabric::Network) -> (System<'static>, usize) {
        let mut system = System::new(vec![0]).unwrap().with_network(network);
        let tx = system
            .reserve(
                Request {
                    source: 0,
                    initiator: None,
                    id: 0,
                    address: PhysicalAddress(0),
                    operation: Operation::Read { size: 2 },
                    priority: 0,
                },
                0,
            )
            .unwrap();
        system.transactions.get_mut(&tx).unwrap().record.result =
            Some(ResponseResult::ReadData(vec![1, 2].into()));
        (system, tx)
    }

    #[test]
    fn direct_response_overflow_preserves_counters() {
        let mut network = fabric::Network::default();
        network.entries.insert(0, Receiver::DirectRouter);
        let (mut system, tx) = pending_read_response(network);
        system.direct_stats.round_trip_ticks = u64::MAX;
        let before = system.direct_stats;
        assert_eq!(
            system.direct_response(1, tx, None).unwrap_err(),
            "interconnect round trip counter overflow"
        );
        assert_eq!(system.direct_stats, before);
        system.direct_stats.round_trip_ticks = 0;
        system.direct_stats.response_bytes = u64::MAX - 1;
        let before = system.direct_stats;
        assert_eq!(
            system.direct_response(1, tx, None).unwrap_err(),
            "interconnect response byte counter overflow"
        );
        assert_eq!(system.direct_stats, before);
    }

    #[test]
    fn response_overflow_preserves_return_path_and_port() {
        let rate = bandwidth::Bandwidth {
            bytes_per_cycle: NonZeroU64::MIN,
            period: NonZeroU64::MIN,
        };
        let mut network = fabric::Network::default();
        network.hops.push(fabric::Hop {
            name: "buffer".into(),
            depth: 0,
            capacity: 1,
            bandwidth: Some(rate),
            forward: 0,
            response: u64::MAX,
            offer_limits: vec![1],
            links: vec![],
        });
        let (mut system, tx) = pending_read_response(network);
        system.record_submission(tx);
        system.record_admission(tx, TargetSend::Accepted, false);
        system
            .transfers
            .entry(tx)
            .or_default()
            .path
            .push(fabric::ReturnPath {
                hop: 0,
                entered_at: 0,
                input_rank: 0,
            });
        system.record_admission(tx, TargetSend::Accepted, false);
        system.transfer_layers[0]
            .reserve_response(0, rate, 0, 0, 0, |_| Ok(()))
            .unwrap();
        assert_eq!(
            system.return_response(tx, None).unwrap_err(),
            "response header overflow"
        );
        assert_eq!(system.transfers[&tx].path.len(), 1);
        assert_eq!(system.transfers[&tx].payload_ticks, 0);
        assert_eq!(system.arbiters[0].stats.response_wait_ticks, 0);
        assert_eq!(system.queue.next_tick(), None);
        system.network.hops[0].response = 1;
        system.arbiters[0].stats.response_wait_ticks = u64::MAX;
        assert_eq!(
            system.return_response(tx, None).unwrap_err(),
            "response layer wait counter overflow"
        );
        assert_eq!(system.arbiters[0].stats.response_wait_ticks, u64::MAX);
        system.arbiters[0].stats.response_wait_ticks = 0;
        system.return_response(tx, None).unwrap();
        assert!(system.transfers[&tx].path.is_empty());
        assert_eq!(system.transfers[&tx].payload_ticks, 2);
        assert_eq!(system.arbiters[0].stats.response_wait_ticks, 1);
        assert_eq!(system.queue.next_tick(), Some(Tick(2)));
        let mut totals = Layers::new();
        system.snapshot_ports(&mut totals);
        assert_eq!(totals["hop/0.0/1"]["responses"], 1);
    }

    #[test]
    fn buffered_write_visibility_across_two_target_rejections() {
        struct Burst(Vec<Operation>);
        impl Source for Burst {
            fn request_window(&self) -> std::num::NonZeroUsize {
                std::num::NonZeroUsize::new(self.0.len()).unwrap()
            }
            fn on_event(&mut self, _: u64, event: SourceEvent) -> Vec<SourceAction> {
                if !matches!(event, SourceEvent::Wake) {
                    return vec![];
                }
                self.0
                    .iter()
                    .cloned()
                    .enumerate()
                    .map(|(id, operation)| SourceAction::Send {
                        at: 0,
                        id: id as u64,
                        address: crate::address::PhysicalAddress(0),
                        operation,
                    })
                    .collect()
            }
        }
        let mut network = fabric::Network::default();
        network.hops.push(fabric::Hop {
            bandwidth: None,
            name: "buffer".into(),
            depth: 0,
            capacity: 1,
            forward: 1,
            response: 0,
            offer_limits: vec![1],
            links: vec![fabric::Link {
                range: 0..16,
                receiver: Receiver::Target(0),
            }],
        });
        network
            .entries
            .insert(1, Receiver::Router(fabric::Ingress { hop: 0, rank: 0 }));
        let mut system = System::new(vec![0, 1]).unwrap().with_network(network);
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
        system
            .add_source(0, 0, Burst(vec![Operation::Read { size: 1 }; 2]))
            .unwrap();
        system
            .add_source(1, 0, Burst(vec![Operation::Write { data: vec![42] }]))
            .unwrap();
        let expected = [(0, 0), (1, 0), (10, 0), (19, 0), (20, 42), (29, 42)];
        let mut budgets = expected
            .iter()
            .map(|&(tick, _)| tick)
            .chain([100])
            .map(|ticks| RunLimits { events: 100, ticks });
        let mut snapshots = Vec::new();
        let run = system
            .run_controlled(budgets.next().unwrap(), None, |_, tick, system| {
                snapshots.push((tick.0, system.routes[&0].target.observe(0).unwrap()));
                Ok(budgets.next())
            })
            .unwrap();
        assert_eq!(snapshots, expected);
        assert!(run.drain_complete);
        for read in run.transactions.iter().filter(|tx| tx.request.source == 0) {
            assert_eq!(read.result, Some(ResponseResult::ReadData(vec![0].into())));
        }
        let relayed = run
            .transactions
            .iter()
            .find(|tx| tx.request.source == 1)
            .unwrap();
        assert_eq!(
            (
                relayed.accepted_at,
                relayed.completed_at,
                relayed.delivered_at
            ),
            (Some(0), Some(30), Some(30))
        );
        assert_eq!(relayed.result, Some(ResponseResult::WriteAck));
        assert_eq!(relayed.attempts, [0, 1, 10, 20]);
        assert_eq!(relayed.retries, [10, 20]);
        assert_eq!(run.interconnects["buffer"].accepted, 1);
        assert_eq!(run.interconnects["buffer"].responses, 1);
        assert_eq!(run.interconnects["buffer"].capacity_wait_ticks, 0);
        assert_eq!(run.transactions.len(), 3);
    }

    #[test]
    fn component_identity_rejects_empty_and_duplicate_names_without_scheduling_them() {
        let log = RefCell::default();
        let mut system = System::new(vec![]).unwrap();
        for (name, valid) in [("", false), ("timer", true), ("timer", false)] {
            let result = system.add_component(
                name,
                Tick(2),
                Countdown {
                    name,
                    log: &log,
                    remaining: 1,
                },
            );
            assert_eq!(result.is_ok(), valid, "{name:?}");
        }
        let run = system
            .run(RunLimits {
                ticks: 3,
                events: 5,
            })
            .unwrap();
        assert_eq!(run.events, 1);
        assert_eq!(log.into_inner(), [("timer", Tick(2))]);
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

    #[test]
    fn transaction_sequence_exhaustion_preserves_live_state() {
        let mut system = System::new(vec![0]).unwrap();
        system.next_tx = usize::MAX;
        let error = system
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
            .unwrap_err();
        assert_eq!(error, "transaction sequence exhausted");
        assert!(system.live.is_empty());
        assert_eq!(system.next_tx, usize::MAX);
        assert!(system.transactions.is_empty());
    }
}
