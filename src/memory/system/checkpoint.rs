use super::*;
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize)]
enum Wake {
    Cpu(SourceId),
    Target(u64, TargetPhase),
}

#[derive(Serialize, Deserialize)]
struct RouteState {
    target: TargetState,
    stats: TargetStats,
    next_port: usize,
    retry_ready: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SystemState {
    pub events: u64,
    pub tick: Tick,
    pub trace: bool,
    pub drain_budget: u64,
    queue: Queue<Wake>,
    interrupt_waiter: Option<SourceId>,
    cpu: serde_json::Value,
    boot: Option<crate::boot_stats::State>,
    storage: atomic::Reservations,
    routes: BTreeMap<u64, RouteState>,
    caches: BTreeMap<SourceId, cache_port::PortState>,
    arbiters: Vec<(usize, InterconnectStats)>,
    transfer_layers: Vec<fabric::TransferLayers>,
    direct_stats: InterconnectStats,
    transactions: BTreeMap<usize, Transaction>,
    completed_transfers: Vec<Transaction>,
    region_start: Option<Layers>,
    region_layers: Vec<Layers>,
    next_tx: usize,
    deliveries: u64,
    stats: TransactionStats,
}

impl System<'_> {
    fn checkpoint_source(&self) -> Result<SourceId, String> {
        let mut devices = BTreeSet::new();
        for source in self
            .routes
            .values()
            .filter_map(|r| r.target.checkpoint_source())
        {
            if !devices.insert(source)
                || !self
                    .sources
                    .get(&source)
                    .is_some_and(|s| s.as_source().is_reactive())
            {
                return Err("invalid checkpoint device request port".into());
            }
        }
        if !self.private.is_empty() || self.sources.len() != devices.len() + 1 {
            return Err("checkpoint requires a single CPU without private components".into());
        }
        if let Some(route) = self
            .routes
            .values()
            .find(|r| !r.target.supports_checkpoint())
        {
            return Err(format!("{} does not support checkpointing", route.name));
        }
        self.sources
            .iter()
            .find_map(|(&id, source)| source.as_cpu().map(|_| id))
            .ok_or_else(|| "checkpoint requires a CPU".into())
    }

    pub(crate) fn is_stopping(&self) -> bool {
        self.stopping.is_some()
    }

    pub(crate) fn begin_checkpoint_drain(&mut self, tick: Tick) -> Result<(), String> {
        let id = self.checkpoint_source()?;
        let at = tick
            .0
            .checked_add(1)
            .ok_or("checkpoint drain tick overflow")?;
        self.begin_drain_targets(Tick(at))?;
        self.sources
            .get_mut(&id)
            .unwrap()
            .as_cpu_mut()
            .unwrap()
            .pause_fetch(true);
        Ok(())
    }

    pub(crate) fn end_checkpoint_drain(&mut self) {
        for source in self.sources.values_mut() {
            if let Some(cpu) = source.as_cpu_mut() {
                cpu.pause_fetch(false);
            }
        }
        if self.stopping.is_none() {
            for route in self.routes.values_mut() {
                route.target.end_drain();
            }
        }
    }

    pub(crate) fn checkpoint_ready(&self) -> bool {
        if self.stopping.is_some()
            || self.failure.is_some()
            || self.exit_latched
            || self.in_flight != 0
            || !self.in_target.is_empty()
            || !self.paths.is_empty()
            || !self.payloads.is_empty()
            || !self.ram_waiters.is_empty()
            || !self.awakened.is_empty()
            || !self.pending_arrivals.is_empty()
            || self.live.values().any(|live| !live.is_empty())
            || self.instruction_sync.is_some()
            || !self.finished_inputs.is_empty()
            || self.pending_input_wakes + self.interrupt_waiters.len() as u64 != 1
        {
            return false;
        }
        self.sources.values().all(|s| match s {
            RegisteredSource::Cpu(cpu) => cpu.checkpoint_ready(),
            RegisteredSource::Generic(source) => source.is_reactive() && !source.has_pending_work(),
        }) && self
            .routes
            .values()
            .all(|r| r.pending.is_empty() && !r.arbitrate_scheduled && r.target.pending_work() == 0)
            && self.queue.len()
                == self.pending_input_wakes as usize
                    + self
                        .routes
                        .values()
                        .map(|r| r.scheduled_wakes.len())
                        .sum::<usize>()
    }

    pub(crate) fn save(&self, events: u64, tick: Tick) -> Result<SystemState, String> {
        let id = self.checkpoint_source()?;
        if !self.checkpoint_ready() {
            return Err("system is not at a drained CPU boundary".into());
        }
        let queue = self.queue.try_map(|at, event| match event {
            Event::Wake(source) if *source == id => Ok(Wake::Cpu(id)),
            Event::TargetWake { base, phase }
                if self.routes[base].scheduled_wakes.contains(&at) =>
            {
                Ok(Wake::Target(*base, *phase))
            }
            _ => Err("pending event prevents checkpoint".into()),
        })?;
        let cpu = self.sources[&id].as_cpu().unwrap().save_cpu()?;
        let mut routes = BTreeMap::new();
        for (&base, route) in &self.routes {
            routes.insert(
                base,
                RouteState {
                    target: route.target.save_target()?,
                    stats: route.stats.clone(),
                    next_port: route.next_port,
                    retry_ready: route.retry_ready,
                },
            );
        }
        let mut transactions = BTreeMap::new();
        for (&tx, tracked) in &self.transactions {
            if tracked.record.delivered_at.is_none() && tracked.record.withdrawn_at.is_none() {
                return Err("unfinished transaction prevents checkpoint".into());
            }
            transactions.insert(tx, tracked.record.clone());
        }
        Ok(SystemState {
            events,
            tick,
            queue,
            interrupt_waiter: self.interrupt_waiters.first().copied(),
            cpu,
            boot: self.boot.as_ref().map(crate::boot_stats::BootStats::save),
            routes,
            caches: self
                .caches
                .iter()
                .map(|(&id, cache)| Ok((id, cache.save()?)))
                .collect::<Result<_, String>>()?,
            transactions,
            trace: self.trace,
            drain_budget: self.drain_budget,
            storage: self.storage.save(),
            arbiters: self
                .arbiters
                .iter()
                .map(fabric::Arbiter::save)
                .collect::<Result<_, _>>()?,
            transfer_layers: self.transfer_layers.clone(),
            direct_stats: self.direct_stats,
            completed_transfers: self.completed_transfers.clone(),
            region_start: self.region_start.clone(),
            region_layers: self.region_layers.clone(),
            next_tx: self.next_tx,
            deliveries: self.deliveries,
            stats: self.stats,
        })
    }

    pub(super) fn restore(&mut self, state: SystemState) -> Result<(), String> {
        let id = self.checkpoint_source()?;
        if state.tick < state.queue.now()
            || state
                .queue
                .next_tick()
                .is_some_and(|next| next < state.tick)
            || self.caches.keys().ne(state.caches.keys())
            || self.routes.keys().ne(state.routes.keys())
            || self.arbiters.len() != state.arbiters.len()
            || self.transfer_layers.len() != state.transfer_layers.len()
        {
            return Err("invalid checkpoint topology or time".into());
        }
        if state
            .routes
            .values()
            .any(|route| route.next_port >= self.ranks.len())
        {
            return Err("invalid target arbitration cursor".into());
        }
        for ((hop, layers), arbiter) in self
            .network
            .hops
            .iter()
            .zip(&state.transfer_layers)
            .zip(&state.arbiters)
        {
            layers.validate(hop, arbiter, state.tick)?;
        }
        for route in self.routes.values_mut() {
            route.scheduled_wakes.clear();
        }
        let mut cpu_pending = false;
        self.queue = state.queue.try_map(|at, event| match *event {
            Wake::Cpu(source) if source == id && !cpu_pending => {
                cpu_pending = true;
                Ok(Event::Wake(id))
            }
            Wake::Target(base, phase)
                if self
                    .routes
                    .get_mut(&base)
                    .is_some_and(|route| route.scheduled_wakes.insert(at)) =>
            {
                Ok(Event::TargetWake { base, phase })
            }
            _ => Err("invalid checkpoint wake".into()),
        })?;
        match (cpu_pending, state.interrupt_waiter) {
            (true, None) => self.pending_input_wakes = 1,
            (false, Some(source)) if source == id => {
                self.interrupt_waiters.insert(id);
            }
            _ => return Err("invalid checkpoint CPU wake or interrupt waiter".into()),
        }
        self.source_starts.clear();
        self.sources
            .get_mut(&id)
            .unwrap()
            .as_cpu_mut()
            .unwrap()
            .restore_cpu(state.cpu)?;
        match (&self.boot, state.boot) {
            (Some(boot), Some(saved)) => boot.restore(saved)?,
            (None, None) => (),
            _ => return Err("checkpoint boot platform mismatch".into()),
        }
        self.storage.restore(state.storage);
        for (cache, saved) in self.caches.values_mut().zip(state.caches.into_values()) {
            cache.restore(saved)?;
        }
        for (route, saved) in self.routes.values_mut().zip(state.routes.into_values()) {
            route.target.restore_target(saved.target)?;
            route.stats = saved.stats;
            route.next_port = saved.next_port;
            route.retry_ready = saved.retry_ready;
        }
        for (arbiter, saved) in self.arbiters.iter_mut().zip(state.arbiters) {
            arbiter.restore(saved)?;
        }
        self.transfer_layers = state.transfer_layers;
        self.direct_stats = state.direct_stats;
        self.transactions = state
            .transactions
            .into_iter()
            .map(|(id, record)| {
                (
                    id,
                    TrackedTransaction {
                        record,
                        cache_receiver: None,
                    },
                )
            })
            .collect();
        self.completed_transfers = state.completed_transfers;
        self.region_start = state.region_start;
        self.region_layers = state.region_layers;
        self.next_tx = state.next_tx;
        self.deliveries = state.deliveries;
        self.stats = state.stats;
        Ok(())
    }
}
