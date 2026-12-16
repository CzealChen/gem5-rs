use super::config::{Config, DecodedAddress, QosPolicyConfig, Rank};
use super::qos::{QosPolicy, build_policy};
use super::refresh::Refresh;
use super::scheduler::{SchedulerPolicy, choose_with_policy};
#[cfg(test)]
use super::timing::PreparedCommand;
use super::timing::{Burst, Command, Device, Direction};
use crate::address::PhysicalAddress;
use crate::clock::{Tick, ticks_from_picoseconds};
use crate::memory::{Fault, TargetRequestId};
use std::cmp::{Ordering, Reverse};
use std::collections::{BinaryHeap, VecDeque};
use std::num::NonZeroUsize;

#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ControllerSettings {
    pub read_buffer: NonZeroUsize,
    pub write_buffer: NonZeroUsize,
    pub write_low_threshold: NonZeroUsize,
    pub write_high_threshold: NonZeroUsize,
    pub min_reads_per_switch: usize,
    pub min_writes_per_switch: usize,
    pub max_parent_requests: NonZeroUsize,
    #[serde(default)]
    pub scheduler: SchedulerPolicy,
    pub frontend_latency: Tick,
    pub backend_latency: Tick,
}

impl ControllerSettings {
    pub fn ddr4_2400_8x8(ticks_per_second: u64) -> Result<Self, String> {
        const READ_BUFFER_SIZE: usize = 64;
        const WRITE_BUFFER_SIZE: usize = 128;
        const WRITE_LOW_THRESHOLD: usize = WRITE_BUFFER_SIZE * 50 / 100;
        const WRITE_HIGH_THRESHOLD: usize = WRITE_BUFFER_SIZE * 85 / 100;

        let latency = |name: &str| {
            ticks_from_picoseconds(10_000, ticks_per_second).map_err(|error| {
                format!("DRAM {name} latency at {ticks_per_second} ticks/s: {error:?}")
            })
        };
        let settings = Self {
            read_buffer: NonZeroUsize::new(READ_BUFFER_SIZE).expect("preset read buffer"),
            write_buffer: NonZeroUsize::new(WRITE_BUFFER_SIZE).expect("preset write buffer"),
            write_low_threshold: NonZeroUsize::new(WRITE_LOW_THRESHOLD)
                .expect("preset write low threshold"),
            write_high_threshold: NonZeroUsize::new(WRITE_HIGH_THRESHOLD)
                .expect("preset write high threshold"),
            min_reads_per_switch: 16,
            min_writes_per_switch: 16,
            max_parent_requests: NonZeroUsize::new(READ_BUFFER_SIZE + WRITE_BUFFER_SIZE)
                .expect("preset parent bound"),
            scheduler: SchedulerPolicy::Frfcfs,
            frontend_latency: latency("frontend")?,
            backend_latency: latency("backend")?,
        };
        settings.validate()?;
        Ok(settings)
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.write_low_threshold.get() >= self.write_buffer.get() {
            return Err(format!(
                "DRAM write low threshold {} must be below write buffer {}",
                self.write_low_threshold, self.write_buffer
            ));
        }
        if self.write_high_threshold.get() < self.write_low_threshold.get() {
            return Err(format!(
                "DRAM write high threshold {} must not be below low threshold {}",
                self.write_high_threshold, self.write_low_threshold
            ));
        }
        if self.write_high_threshold.get() > self.write_buffer.get() {
            return Err(format!(
                "DRAM write high threshold {} must not exceed write buffer {}",
                self.write_high_threshold, self.write_buffer
            ));
        }
        ResponseLatency::new(self)?;
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AdmissionError {
    Fault(Fault),
    RequestExceedsBuffer {
        at_least_bursts: usize,
        capacity: usize,
    },
    Overflow,
}

#[derive(Clone, Copy, Debug)]
struct ResponseLatency {
    frontend: Tick,
    read: Tick,
}

impl ResponseLatency {
    fn new(settings: &ControllerSettings) -> Result<Self, String> {
        let read = settings
            .frontend_latency
            .0
            .checked_add(settings.backend_latency.0)
            .map(Tick)
            .ok_or_else(|| {
                format!(
                    "DRAM read response latency {} + {} exceeds the tick range",
                    settings.frontend_latency, settings.backend_latency
                )
            })?;
        Ok(Self {
            frontend: settings.frontend_latency,
            read,
        })
    }

    fn frontend_at(self, at: Tick) -> Option<Tick> {
        at.0.checked_add(self.frontend.0).map(Tick)
    }

    fn read_at(self, device_ready_at: Tick) -> Option<Tick> {
        device_ready_at.0.checked_add(self.read.0).map(Tick)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Fragment {
    accepted: Tick,
    start: PhysicalAddress,
    end: PhysicalAddress,
    decoded: DecodedAddress,
    priority: u8,
}

impl Fragment {
    fn burst(&self, direction: Direction) -> Burst {
        Burst {
            bank: self.decoded.bank,
            row: self.decoded.row,
            direction,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct QueuedRead {
    parent: usize,
    burst: Burst,
    accepted: Tick,
    priority: u8,
}

#[derive(Clone, Copy, Debug)]
struct RetryWait {
    parent_blocked: bool,
}

#[derive(Clone, Copy, Debug)]
struct HostReply {
    at: Tick,
    seq: u64,
    next_seq: u64,
}

impl HostReply {
    fn preflight(at: Tick, seq: u64) -> Result<Self, AdmissionError> {
        let next_seq = seq.checked_add(1).ok_or(AdmissionError::Overflow)?;
        Ok(Self { at, seq, next_seq })
    }
}

enum ParentKind {
    Read { remaining: usize },
    Ready,
}

struct Parent<Payload> {
    id: TargetRequestId,
    payload: Payload,
    kind: ParentKind,
}

#[derive(Clone, Copy, Debug)]
struct Scheduled<T> {
    at: Tick,
    seq: u64,
    value: T,
}

impl<T> PartialEq for Scheduled<T> {
    fn eq(&self, other: &Self) -> bool {
        (self.at, self.seq) == (other.at, other.seq)
    }
}

impl<T> Eq for Scheduled<T> {}

impl<T> Ord for Scheduled<T> {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.at, self.seq).cmp(&(other.at, other.seq))
    }
}

impl<T> PartialOrd for Scheduled<T> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct Statistics {
    pub reads: u64,
    pub writes: u64,
    pub read_rejections: u64,
    pub write_rejections: u64,
    pub completed: u64,
    pub forwarded: u64,
    pub merged: u64,
    pub read_bursts: u64,
    pub write_bursts: u64,
    pub peak_read_buffer: u64,
    pub peak_write_buffer: u64,
    pub row_hits: u64,
    pub row_misses: u64,
    pub row_conflicts: u64,
    pub switches: u64,
    pub refreshes: u64,
    pub refresh_ticks: u64,
    pub active_powerdown_ticks: u64,
    pub precharge_powerdown_ticks: u64,
    pub self_refresh_ticks: u64,
    pub activations: u64,
    pub precharges: u64,
    pub active_ticks: u64,
    pub precharge_ticks: u64,
    pub activation_energy_pj: u64,
    pub precharge_energy_pj: u64,
    pub read_energy_pj: u64,
    pub write_energy_pj: u64,
    pub refresh_energy_pj: u64,
    pub background_energy_pj: u64,
    pub energy_pj: u64,
    pub average_power_uw: u64,
    pub wait_ticks: u64,
    pub service_ticks: u64,
}

struct ControllerState<Payload> {
    stats: Statistics,
    last_direction: Option<Direction>,
    device_ready: BinaryHeap<Reverse<Scheduled<usize>>>,
    host_due: BinaryHeap<Reverse<Scheduled<usize>>>,
    read_queue: VecDeque<QueuedRead>,
    write_queue: VecDeque<Fragment>,
    write_data_end: BinaryHeap<Reverse<Tick>>,
    parent_slots: Vec<Option<Parent<Payload>>>,
    parent_count: usize,
    read_bursts: usize,
    next_seq: u64,
    request_event: Option<Tick>,
    read_retry: Option<RetryWait>,
    write_retry: Option<RetryWait>,
    draining: bool,
}

impl<Payload> Default for ControllerState<Payload> {
    fn default() -> Self {
        Self {
            stats: Statistics::default(),
            last_direction: None,
            device_ready: BinaryHeap::new(),
            host_due: BinaryHeap::new(),
            read_queue: VecDeque::new(),
            write_queue: VecDeque::new(),
            write_data_end: BinaryHeap::new(),
            parent_slots: Vec::new(),
            parent_count: 0,
            read_bursts: 0,
            next_seq: 0,
            request_event: None,
            read_retry: None,
            write_retry: None,
            draining: false,
        }
    }
}

impl<Payload> ControllerState<Payload> {
    fn insert_parent(&mut self, parent: Parent<Payload>) -> usize {
        let slot = self
            .parent_slots
            .iter()
            .position(Option::is_none)
            .unwrap_or(self.parent_slots.len());
        if slot == self.parent_slots.len() {
            self.parent_slots.push(Some(parent));
        } else {
            self.parent_slots[slot] = Some(parent);
        }
        self.parent_count += 1;
        slot
    }

    fn schedule_ready_parent(&mut self, id: TargetRequestId, payload: Payload, reply: HostReply) {
        let parent = Parent {
            id,
            payload,
            kind: ParentKind::Ready,
        };
        let slot = self.insert_parent(parent);
        self.host_due.push(Reverse(Scheduled {
            at: reply.at,
            seq: reply.seq,
            value: slot,
        }));
        self.next_seq = reply.next_seq;
    }
}

pub(crate) struct Advance<Payload> {
    pub due: Vec<(TargetRequestId, Payload)>,
    #[cfg(test)]
    pub commands: Vec<PreparedCommand>,
    pub retry: bool,
}

pub(crate) struct Controller<Payload> {
    config: Config,
    device: Device,
    settings: ControllerSettings,
    response: ResponseLatency,
    read_device_latency: Tick,
    state: ControllerState<Payload>,
    refreshes: Vec<Refresh>,
    next_burst_at: Tick,
    command_offset: Tick,
    t_burst: Tick,
    read_to_write_gap: Tick,
    write_to_read_gap: Tick,
    tck: Tick,
    t_xp: Tick,
    t_xs: Tick,
    powerdown: bool,
    qos_priorities: usize,
    qos_policy: Box<dyn QosPolicy>,
    power_states: Vec<PowerState>,
    power_state_ticks: Vec<Tick>,
    bus_state: Direction,
    bus_next: Direction,
    reads_this_time: usize,
    writes_this_time: usize,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
enum PowerState {
    #[default]
    Awake,
    ActivePowerdown,
    PrechargePowerdown,
    SelfRefresh,
}

#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) struct ControllerCheckpoint {
    device: Device,
    stats: Statistics,
    last_direction: Option<Direction>,
    next_seq: u64,
    request_event: Option<Tick>,
    next_refresh: Vec<Tick>,
    next_burst_at: Tick,
    bus_state: Direction,
    bus_next: Direction,
    reads_this_time: usize,
    writes_this_time: usize,
    power_states: Vec<PowerState>,
    power_state_ticks: Vec<Tick>,
    qos_policy: QosPolicyConfig,
}

impl<Payload> Controller<Payload> {
    fn require_drained(&self) -> Result<(), String> {
        let state = &self.state;
        if self.pending() != 0
            || state.draining
            || !state.read_queue.is_empty()
            || state.read_bursts != 0
            || !state.device_ready.is_empty()
            || !state.host_due.is_empty()
            || state.read_retry.is_some()
            || state.write_retry.is_some()
        {
            return Err("DRAM controller is not drained".into());
        }
        Ok(())
    }

    pub(crate) fn save(&self) -> Result<ControllerCheckpoint, String> {
        self.require_drained()?;
        let state = &self.state;
        Ok(ControllerCheckpoint {
            device: self.device.clone(),
            stats: state.stats.clone(),
            last_direction: state.last_direction,
            next_seq: state.next_seq,
            request_event: state.request_event,
            next_refresh: self
                .refreshes
                .iter()
                .map(Refresh::event_at)
                .collect::<Option<Vec<_>>>()
                .ok_or("DRAM refresh in progress")?,
            next_burst_at: self.next_burst_at,
            bus_state: self.bus_state,
            bus_next: self.bus_next,
            reads_this_time: self.reads_this_time,
            writes_this_time: self.writes_this_time,
            power_states: self.power_states.clone(),
            power_state_ticks: self.power_state_ticks.clone(),
            qos_policy: self.qos_policy.state(),
        })
    }

    pub(crate) fn restore(
        &mut self,
        saved: ControllerCheckpoint,
        restore_contents: impl FnOnce() -> Result<(), String>,
    ) -> Result<(), String> {
        self.require_drained()?;
        let stats = &saved.stats;
        let bursts = u128::from(stats.read_bursts) + u128::from(stats.write_bursts);
        let rows = u128::from(stats.row_hits)
            + u128::from(stats.row_misses)
            + u128::from(stats.row_conflicts);
        let valid_peak = |peak: u64, issued: u64, capacity: NonZeroUsize| {
            (peak == 0) == (issued == 0) && peak <= issued && peak <= capacity.get() as u64
        };
        if stats.reads.checked_add(stats.writes) != Some(stats.completed)
            || stats.completed.checked_add(stats.read_bursts) != Some(saved.next_seq)
            || bursts != rows
            || !valid_peak(
                stats.peak_read_buffer,
                stats.read_bursts,
                self.settings.read_buffer,
            )
            || !valid_peak(
                stats.peak_write_buffer,
                stats.write_bursts,
                self.settings.write_buffer,
            )
        {
            return Err("invalid drained DRAM controller accounting".into());
        }
        self.device.validate_checkpoint(&saved.device)?;
        if saved.next_refresh.len() != self.refreshes.len() {
            return Err("DRAM refresh state rank count mismatch".into());
        }
        if saved.power_states.len() != self.power_states.len()
            || saved.power_state_ticks.len() != self.power_state_ticks.len()
        {
            return Err("DRAM power state rank count mismatch".into());
        }
        restore_contents()?;
        self.device = saved.device;
        self.state = ControllerState {
            stats: saved.stats,
            last_direction: saved.last_direction,
            next_seq: saved.next_seq,
            request_event: saved.request_event,
            ..ControllerState::default()
        };
        for (refresh, next_prepare) in self.refreshes.iter_mut().zip(saved.next_refresh) {
            refresh.restore_idle(next_prepare);
        }
        self.next_burst_at = saved.next_burst_at;
        self.bus_state = saved.bus_state;
        self.bus_next = saved.bus_next;
        self.reads_this_time = saved.reads_this_time;
        self.writes_this_time = saved.writes_this_time;
        self.power_states = saved.power_states;
        self.power_state_ticks = saved.power_state_ticks;
        self.qos_policy = build_policy(&saved.qos_policy, self.qos_priorities);
        Ok(())
    }

    pub(crate) fn new(
        config: Config,
        settings: ControllerSettings,
        start_tick: Tick,
    ) -> Result<Self, String> {
        settings.validate()?;
        let snapshot = config.snapshot();
        let timing = snapshot.timing;
        let command_offset = checked_add(timing.t_rp, timing.t_rcd.max(timing.t_rcd_wr))
            .ok_or_else(|| "DRAM startup timing overflow".to_string())?;
        let read_device_latency = checked_add(timing.t_cl, timing.t_burst)
            .ok_or_else(|| "DRAM read device latency overflow".to_string())?;
        let response = ResponseLatency::new(&settings)?;
        let next_burst_at = checked_add(start_tick, command_offset)
            .ok_or_else(|| format!("DRAM startup tick overflow at {}", start_tick.0))?;
        let mut device = Device::new(&config);
        device.start_energy(start_tick);
        let total_ranks = snapshot.geometry.ranks_per_channel * snapshot.geometry.channels;
        let refreshes = (0..total_ranks)
            .map(|_| Refresh::new(start_tick, &timing))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self {
            config,
            device,
            settings,
            response,
            read_device_latency,
            state: ControllerState::default(),
            refreshes,
            next_burst_at,
            command_offset,
            t_burst: timing.t_burst,
            read_to_write_gap: timing.t_rtw.min(timing.t_cs),
            write_to_read_gap: timing.t_wtr.min(timing.t_cs),
            tck: timing.tck,
            t_xp: timing.t_xp,
            t_xs: timing.t_xs,
            powerdown: snapshot.enable_dram_powerdown,
            qos_priorities: snapshot.qos_priorities as usize,
            qos_policy: build_policy(&snapshot.qos_policy, snapshot.qos_priorities as usize),
            power_states: vec![PowerState::Awake; total_ranks as usize],
            power_state_ticks: vec![Tick(0); total_ranks as usize],
            bus_state: Direction::Read,
            bus_next: Direction::Read,
            reads_this_time: 0,
            writes_this_time: 0,
        })
    }

    #[cfg(test)]
    pub(crate) fn admit_read(
        &mut self,
        now: Tick,
        address: PhysicalAddress,
        size: usize,
    ) -> Result<Option<Admission<'_, Payload>>, AdmissionError> {
        self.admit_read_with_priority(now, address, size, 0)
    }

    #[cfg(test)]
    pub(crate) fn admit_read_with_priority(
        &mut self,
        now: Tick,
        address: PhysicalAddress,
        size: usize,
        priority: u8,
    ) -> Result<Option<Admission<'_, Payload>>, AdmissionError> {
        self.admit_read_with_requestor(now, address, size, priority, 0)
    }

    pub(crate) fn admit_read_with_requestor(
        &mut self,
        now: Tick,
        address: PhysicalAddress,
        size: usize,
        priority: u8,
        requestor: u64,
    ) -> Result<Option<Admission<'_, Payload>>, AdmissionError> {
        let capacity = self.settings.read_buffer.get();
        let fragments = split_fragments(&self.config, address, size, capacity, now, 0)?;
        let remaining = capacity.checked_sub(self.state.read_bursts).ok_or(
            AdmissionError::RequestExceedsBuffer {
                at_least_bursts: self.state.read_bursts,
                capacity,
            },
        )?;
        let parent_blocked = self.state.parent_count >= self.settings.max_parent_requests.get();
        if parent_blocked || fragments.len() > remaining {
            self.state.stats.read_rejections += 1;
            self.state.read_retry = Some(RetryWait { parent_blocked });
            return Ok(None);
        }
        let total = fragments.len();
        let mut pending = fragments;
        for fragment in &mut pending {
            let bytes = fragment.end.0 - fragment.start.0;
            let scheduled = self.qos_policy.schedule(requestor, bytes, priority);
            fragment.priority = self.clamp_priority(scheduled);
        }
        pending.retain(|fragment| {
            !self.state.write_queue.iter().any(|write| {
                write.decoded.burst == fragment.decoded.burst
                    && write.start.0 <= fragment.start.0
                    && fragment.end.0 <= write.end.0
            })
        });
        let reply = if pending.is_empty() {
            let at = self
                .response
                .frontend_at(now)
                .ok_or(AdmissionError::Overflow)?;
            Some(HostReply::preflight(at, self.state.next_seq)?)
        } else {
            let device_ready = now
                .0
                .checked_add(self.read_device_latency.0)
                .ok_or(AdmissionError::Overflow)?;
            self.response
                .read_at(Tick(device_ready))
                .ok_or(AdmissionError::Overflow)?;
            None
        };
        Ok(Some(Admission {
            state: &mut self.state,
            forwarded: total - pending.len(),
            fragments: pending,
            now,
            reply,
        }))
    }

    #[cfg(test)]
    pub(crate) fn admit_write(
        &mut self,
        now: Tick,
        address: PhysicalAddress,
        size: usize,
    ) -> Result<Option<WriteAdmission<'_, Payload>>, AdmissionError> {
        self.admit_write_with_priority(now, address, size, 0)
    }

    #[cfg(test)]
    pub(crate) fn admit_write_with_priority(
        &mut self,
        now: Tick,
        address: PhysicalAddress,
        size: usize,
        priority: u8,
    ) -> Result<Option<WriteAdmission<'_, Payload>>, AdmissionError> {
        self.admit_write_with_requestor(now, address, size, priority, 0)
    }

    pub(crate) fn admit_write_with_requestor(
        &mut self,
        now: Tick,
        address: PhysicalAddress,
        size: usize,
        priority: u8,
        requestor: u64,
    ) -> Result<Option<WriteAdmission<'_, Payload>>, AdmissionError> {
        let capacity = self.settings.write_buffer.get();
        let fragments = split_fragments(&self.config, address, size, capacity, now, 0)?;
        let remaining = capacity.checked_sub(self.state.write_queue.len()).ok_or(
            AdmissionError::RequestExceedsBuffer {
                at_least_bursts: self.state.write_queue.len(),
                capacity,
            },
        )?;
        let parent_blocked = self.state.parent_count >= self.settings.max_parent_requests.get();
        if parent_blocked || fragments.len() > remaining {
            if !parent_blocked && self.state.request_event.is_none() {
                let next = now.0.checked_add(1).ok_or(AdmissionError::Overflow)?;
                self.state.request_event = Some(Tick(next));
            }
            self.state.stats.write_rejections += 1;
            self.state.write_retry = Some(RetryWait { parent_blocked });
            return Ok(None);
        }
        let mut fragments = fragments;
        for fragment in &mut fragments {
            let bytes = fragment.end.0 - fragment.start.0;
            let scheduled = self.qos_policy.schedule(requestor, bytes, priority);
            fragment.priority = self.clamp_priority(scheduled);
        }
        let reply = HostReply::preflight(
            self.response
                .frontend_at(now)
                .ok_or(AdmissionError::Overflow)?,
            self.state.next_seq,
        )?;
        Ok(Some(WriteAdmission {
            state: &mut self.state,
            fragments,
            now,
            reply,
        }))
    }

    pub(crate) fn end_drain(&mut self) {
        self.state.draining = false;
    }

    pub(crate) fn begin_drain(&mut self, now: Tick) -> Result<(), String> {
        self.state.draining = true;
        if self.state.request_event.is_none()
            && (self.arbitration_pending()
                || self
                    .power_states
                    .iter()
                    .any(|&state| state != PowerState::Awake))
        {
            self.state.request_event = Some(now);
        }
        Ok(())
    }

    fn writes_ready(&self) -> bool {
        !self.state.write_queue.is_empty()
            && (self.state.draining
                || self
                    .state
                    .write_retry
                    .is_some_and(|wait| !wait.parent_blocked)
                || self.state.write_queue.len() > self.settings.write_low_threshold.get())
    }

    fn clamp_priority(&self, priority: u8) -> u8 {
        priority.min(u8::try_from(self.qos_priorities.saturating_sub(1)).unwrap_or(u8::MAX))
    }

    fn arbitration_pending(&self) -> bool {
        !self.state.read_queue.is_empty()
            || self.writes_ready()
            || (self.bus_state == Direction::Write && !self.state.write_queue.is_empty())
    }

    fn select_burst(
        &self,
        direction: Direction,
        tick: Tick,
        selection_min: Tick,
    ) -> Result<Option<usize>, String> {
        let candidates: Vec<(usize, Burst, u8)> = match direction {
            Direction::Read => self
                .state
                .read_queue
                .iter()
                .enumerate()
                .filter(|(_, entry)| {
                    self.refreshes[self.device.rank_of(entry.burst.bank)].is_idle()
                })
                .map(|(index, entry)| (index, entry.burst, entry.priority))
                .collect(),
            Direction::Write => self
                .state
                .write_queue
                .iter()
                .enumerate()
                .filter(|(_, fragment)| {
                    self.refreshes[self.device.rank_of(fragment.decoded.bank)].is_idle()
                })
                .map(|(index, fragment)| (index, fragment.burst(direction), fragment.priority))
                .collect(),
        };
        if candidates.is_empty() {
            return Ok(None);
        }
        let max_priority = candidates
            .iter()
            .map(|(_, _, priority)| *priority)
            .max()
            .expect("candidates are nonempty");
        let candidates: Vec<(usize, Burst, u8)> = candidates
            .into_iter()
            .filter(|(_, _, priority)| *priority == max_priority)
            .collect();
        choose_with_policy(
            &self.device,
            tick,
            selection_min,
            candidates.iter().map(|(_, burst, _)| *burst),
            self.settings.scheduler,
        )
        .map_err(|error| format!("DRAM burst scheduling failed: {error:?}"))
        .map(|selected| selected.map(|position| candidates[position].0))
    }

    fn rank_has_queued_work(&self, rank: usize) -> bool {
        self.state
            .read_queue
            .iter()
            .any(|entry| self.device.rank_of(entry.burst.bank) == rank)
            || self
                .state
                .write_queue
                .iter()
                .any(|fragment| self.device.rank_of(fragment.decoded.bank) == rank)
    }

    fn wake_rank(&mut self, rank: usize, tick: Tick) -> Result<(), String> {
        let state = self.power_states[rank];
        if state == PowerState::Awake {
            return Ok(());
        }
        let delay = if state == PowerState::SelfRefresh {
            self.t_xs
        } else {
            self.t_xp
        };
        let wake_allowed = checked_add(self.power_state_ticks[rank], self.tck)
            .ok_or_else(|| format!("DRAM wake-up tick overflow at rank {rank}"))?;
        let wake_tick = Tick(tick.0.max(wake_allowed.0));
        self.device
            .wake_rank(rank as u32, wake_tick, delay)
            .map_err(|error| format!("DRAM wake timing failed: {error:?}"))?;
        let elapsed = wake_tick
            .0
            .checked_sub(self.power_state_ticks[rank].0)
            .ok_or_else(|| format!("DRAM low-power duration underflow at rank {rank}"))?;
        match state {
            PowerState::Awake => unreachable!(),
            PowerState::ActivePowerdown => self.state.stats.active_powerdown_ticks += elapsed,
            PowerState::PrechargePowerdown => {
                self.state.stats.precharge_powerdown_ticks += elapsed;
            }
            PowerState::SelfRefresh => {
                self.state.stats.self_refresh_ticks += elapsed;
                self.refreshes[rank].restore_idle(wake_tick);
            }
        }
        self.power_states[rank] = PowerState::Awake;
        self.power_state_ticks[rank] = wake_tick;
        self.device.resume_energy_rank(rank as u32, wake_tick);
        Ok(())
    }

    fn sleep_ranks(&mut self, tick: Tick) -> Result<(), String> {
        if !self.powerdown || self.state.draining {
            return Ok(());
        }
        for rank in 0..self.power_states.len() {
            if self.power_states[rank] != PowerState::Awake {
                continue;
            }
            let open = self
                .device
                .rank_has_open_bank(rank as u32)
                .map_err(|error| format!("DRAM power state rank lookup failed: {error:?}"))?;
            self.power_states[rank] = if open {
                PowerState::ActivePowerdown
            } else {
                PowerState::PrechargePowerdown
            };
            self.power_state_ticks[rank] = tick;
            self.device.pause_energy_rank(rank as u32, tick);
        }
        Ok(())
    }

    pub(crate) fn advance(&mut self, now: Tick) -> Result<Advance<Payload>, String> {
        let mut due = Vec::new();
        #[cfg(test)]
        let mut commands = Vec::new();
        let mut retry = false;
        let mut last_tick = None;

        while let Some(tick) = self.next_wake().filter(|at| *at <= now) {
            last_tick = Some(tick);
            let mut read_buffer_released = false;
            let mut write_buffer_released = false;
            let mut parent_slot_released = false;

            while let Some(Reverse(at)) = self.state.write_data_end.peek().copied() {
                if at != tick {
                    break;
                }
                self.state.write_data_end.pop();
            }

            while let Some(Reverse(event)) = self.state.device_ready.peek().copied() {
                if event.at != tick {
                    break;
                }
                let slot = event.value;
                let bursts_remaining = match &self
                    .state
                    .parent_slots
                    .get(slot)
                    .and_then(Option::as_ref)
                    .ok_or_else(|| {
                        format!("DRAM ready event references missing parent slot {slot}")
                    })?
                    .kind
                {
                    ParentKind::Read { remaining } => *remaining,
                    ParentKind::Ready => {
                        return Err(format!(
                            "DRAM ready event references ready parent slot {slot}"
                        ));
                    }
                };
                if bursts_remaining == 0 {
                    return Err(format!(
                        "DRAM ready event references completed parent slot {slot}"
                    ));
                }
                let finishing = bursts_remaining == 1;
                let next_read_bursts = self
                    .state
                    .read_bursts
                    .checked_sub(1)
                    .ok_or("DRAM read burst accounting underflow")?;
                let (host_at, next_seq) = if finishing {
                    let host_at = self.response.read_at(event.at).ok_or_else(|| {
                        format!("DRAM host completion tick overflow at {}", event.at.0)
                    })?;
                    let next_seq = self
                        .state
                        .next_seq
                        .checked_add(1)
                        .ok_or_else(|| "DRAM event sequence exhausted".to_string())?;
                    (Some(host_at), next_seq)
                } else {
                    (None, self.state.next_seq)
                };

                self.state.device_ready.pop();
                self.state.read_bursts = next_read_bursts;
                let parent = self
                    .state
                    .parent_slots
                    .get_mut(slot)
                    .and_then(Option::as_mut)
                    .expect("ready parent slot validated");
                let ParentKind::Read { remaining } = &mut parent.kind else {
                    return Err(format!(
                        "DRAM ready event references ready parent slot {slot}"
                    ));
                };
                *remaining = bursts_remaining - 1;
                if let Some(host_at) = host_at {
                    self.state.host_due.push(Reverse(Scheduled {
                        at: host_at,
                        seq: self.state.next_seq,
                        value: slot,
                    }));
                    self.state.next_seq = next_seq;
                }
                read_buffer_released = true;
            }

            while let Some(Reverse(event)) = self.state.host_due.peek().copied() {
                if event.at != tick {
                    break;
                }
                let slot = event.value;
                if self
                    .state
                    .parent_slots
                    .get(slot)
                    .and_then(Option::as_ref)
                    .is_none()
                {
                    return Err(format!(
                        "DRAM host event references missing parent slot {slot}"
                    ));
                }
                let next_parent_count = self
                    .state
                    .parent_count
                    .checked_sub(1)
                    .ok_or("DRAM parent accounting underflow")?;

                self.state.host_due.pop();
                let parent = self
                    .state
                    .parent_slots
                    .get_mut(slot)
                    .and_then(Option::take)
                    .expect("host parent slot validated");
                self.state.parent_count = next_parent_count;
                self.state.stats.completed += 1;
                due.push((parent.id, parent.payload));
                parent_slot_released = true;
            }

            let global_idle = self.state.parent_count == 0
                && self.state.read_queue.is_empty()
                && self.state.write_queue.is_empty()
                && self.state.device_ready.is_empty()
                && self.state.write_data_end.is_empty()
                && self.state.request_event.is_none()
                && !self.state.draining;
            if self.powerdown {
                for rank in 0..self.power_states.len() {
                    if self.power_states[rank] != PowerState::Awake
                        && (self.state.draining || self.rank_has_queued_work(rank))
                    {
                        self.wake_rank(rank, tick)?;
                    }
                }
                if global_idle {
                    for rank in 0..self.power_states.len() {
                        if self.power_states[rank] == PowerState::PrechargePowerdown
                            && self.refreshes[rank].is_idle()
                            && self.refreshes[rank]
                                .event_at()
                                .is_some_and(|at| at.0 <= tick.0)
                        {
                            let elapsed = tick
                                .0
                                .checked_sub(self.power_state_ticks[rank].0)
                                .ok_or_else(|| {
                                    format!("DRAM low-power duration underflow at rank {rank}")
                                })?;
                            self.state.stats.precharge_powerdown_ticks += elapsed;
                            self.power_states[rank] = PowerState::SelfRefresh;
                            self.power_state_ticks[rank] = tick;
                        }
                    }
                }
                for rank in 0..self.power_states.len() {
                    if !matches!(
                        self.power_states[rank],
                        PowerState::Awake | PowerState::SelfRefresh
                    ) && self.refreshes[rank]
                        .event_at()
                        .is_some_and(|at| at.0 <= tick.0)
                    {
                        self.wake_rank(rank, tick)?;
                    }
                }
            }
            for rank in 0..self.refreshes.len() {
                if self.power_states[rank] != PowerState::SelfRefresh {
                    self.refreshes[rank].prepare_if_due(tick);
                }
            }
            for rank in 0..self.refreshes.len() {
                if let Some(due) = self.refreshes[rank].waiting_to_start() {
                    let plan = self
                        .device
                        .prepare_refresh_rank(tick, Rank(rank as u32))
                        .map_err(|error| format!("DRAM refresh preparation failed: {error:?}"))?;
                    let next_refresh = self.refreshes[rank].started(due, plan.completion_at())?;
                    self.state.stats.refreshes += 1;
                    self.state.stats.refresh_ticks += plan.completion_at().0 - due.0;
                    #[cfg(test)]
                    commands.extend(plan.commands());
                    plan.commit();
                    self.refreshes[rank] = next_refresh;
                } else if self.refreshes[rank].finish_if_done(tick)
                    && self.state.request_event.is_none()
                    && self.arbitration_pending()
                {
                    self.state.request_event = Some(tick);
                }
            }

            while self.state.request_event == Some(tick) {
                let switched = self.bus_state != self.bus_next;
                let (mut reads_this_time, mut writes_this_time) =
                    (self.reads_this_time, self.writes_this_time);
                if switched {
                    match self.bus_state {
                        Direction::Read => reads_this_time = 0,
                        Direction::Write => writes_this_time = 0,
                    }
                }
                let mut direction = self.bus_next;

                if direction == Direction::Read
                    && self.state.read_queue.is_empty()
                    && self.writes_ready()
                {
                    direction = Direction::Write;
                    reads_this_time = 0;
                }
                let empty = match direction {
                    Direction::Read => self.state.read_queue.is_empty(),
                    Direction::Write => self.state.write_queue.is_empty(),
                };
                if empty {
                    self.bus_state = direction;
                    self.reads_this_time = reads_this_time;
                    self.writes_this_time = writes_this_time;
                    self.state.request_event = None;
                    break;
                }

                let turning = switched || self.bus_state != direction;
                let gap = if turning {
                    match direction {
                        Direction::Read => self.write_to_read_gap.0,
                        Direction::Write => self.read_to_write_gap.0,
                    }
                } else {
                    0
                };
                let selection_min = Tick(
                    self.next_burst_at
                        .0
                        .checked_add(gap)
                        .ok_or_else(|| {
                            format!("DRAM selection tick overflow at {}", self.next_burst_at.0)
                        })?
                        .max(tick.0),
                );

                let Some(selected_index) = self.select_burst(direction, tick, selection_min)?
                else {
                    self.state.request_event = None;
                    break;
                };
                let (burst, accepted) = match direction {
                    Direction::Read => {
                        let entry = self.state.read_queue[selected_index];
                        (entry.burst, entry.accepted)
                    }
                    Direction::Write => {
                        let fragment = &self.state.write_queue[selected_index];
                        (fragment.burst(direction), fragment.accepted)
                    }
                };
                let burst_min_column = Tick(self.next_burst_at.0.max(tick.0));
                let (got_more_hits, got_bank_conflict) = match direction {
                    Direction::Read => {
                        let mut hits = false;
                        let mut conflict = false;
                        for (index, entry) in self.state.read_queue.iter().enumerate() {
                            if index == selected_index || entry.burst.bank != burst.bank {
                                continue;
                            }
                            if entry.burst.row == burst.row {
                                hits = true;
                                break;
                            }
                            conflict = true;
                        }
                        (hits, conflict)
                    }
                    Direction::Write => {
                        let mut hits = false;
                        let mut conflict = false;
                        for (index, fragment) in self.state.write_queue.iter().enumerate() {
                            let candidate = fragment.burst(direction);
                            if index == selected_index || candidate.bank != burst.bank {
                                continue;
                            }
                            if candidate.row == burst.row {
                                hits = true;
                                break;
                            }
                            conflict = true;
                        }
                        (hits, conflict)
                    }
                };
                let auto_precharge = self
                    .device
                    .auto_precharge_after(burst, got_more_hits, got_bank_conflict)
                    .map_err(|error| format!("DRAM page policy failed: {error:?}"))?;
                let plan = self
                    .device
                    .prepare_burst_with(burst, tick, burst_min_column, auto_precharge)
                    .map_err(|error| format!("DRAM burst preparation failed: {error:?}"))?;
                let column_issue = plan
                    .commands()
                    .rev()
                    .find_map(|command| match command.command {
                        Command::Read { .. } | Command::Write { .. } => Some(command.issue_at),
                        _ => None,
                    })
                    .ok_or_else(|| "DRAM burst plan contains no column command".to_string())?;
                let data_ready_at = plan.completion_at();
                if direction == Direction::Read {
                    self.response.read_at(data_ready_at).ok_or_else(|| {
                        format!(
                            "DRAM read response tick overflow at device ready {}",
                            data_ready_at.0
                        )
                    })?;
                }
                let next_burst_at =
                    Tick(column_issue.0.checked_add(self.t_burst.0).ok_or_else(|| {
                        format!("DRAM next burst tick overflow at {}", column_issue.0)
                    })?);
                let next_request = Tick(
                    next_burst_at
                        .0
                        .checked_sub(self.command_offset.0)
                        .ok_or_else(|| {
                            format!("DRAM next request tick underflow at {}", next_burst_at.0)
                        })?
                        .max(tick.0),
                );
                let ready_seq = self.state.next_seq;
                let next_sequence = match direction {
                    Direction::Read => Some(
                        ready_seq
                            .checked_add(1)
                            .ok_or_else(|| "DRAM event sequence exhausted".to_string())?,
                    ),
                    Direction::Write => None,
                };

                let mut next_bus_next = direction;
                match direction {
                    Direction::Read => {
                        let next_reads = reads_this_time
                            .checked_add(1)
                            .ok_or_else(|| "DRAM read batch counter overflow".to_string())?;
                        let read_queue_after =
                            self.state.read_queue.len().checked_sub(1).ok_or_else(|| {
                                "DRAM read queue accounting underflow".to_string()
                            })?;
                        let switch_to_writes = self.state.write_queue.len()
                            > self.settings.write_high_threshold.get()
                            && (next_reads >= self.settings.min_reads_per_switch
                                || read_queue_after == 0);
                        reads_this_time = next_reads;
                        if switch_to_writes {
                            next_bus_next = Direction::Write;
                        }
                    }
                    Direction::Write => {
                        let next_writes = writes_this_time
                            .checked_add(1)
                            .ok_or_else(|| "DRAM write batch counter overflow".to_string())?;
                        let write_queue_after =
                            self.state.write_queue.len().checked_sub(1).ok_or_else(|| {
                                "DRAM write queue accounting underflow".to_string()
                            })?;
                        let below_threshold = write_queue_after
                            < self
                                .settings
                                .write_low_threshold
                                .get()
                                .saturating_sub(self.settings.min_writes_per_switch);
                        let switch_to_reads = write_queue_after == 0
                            || (below_threshold && !self.state.draining)
                            || (!self.state.read_queue.is_empty()
                                && next_writes >= self.settings.min_writes_per_switch);
                        writes_this_time = next_writes;
                        if switch_to_reads {
                            next_bus_next = Direction::Read;
                        }
                    }
                }

                let stats = &mut self.state.stats;
                let wait_ticks = stats
                    .wait_ticks
                    .checked_add(column_issue.0 - accepted.0)
                    .ok_or("DRAM wait tick counter overflow")?;
                let service_ticks = stats
                    .service_ticks
                    .checked_add(data_ready_at.0 - column_issue.0)
                    .ok_or("DRAM service tick counter overflow")?;
                #[cfg(test)]
                commands.extend(plan.commands());
                match plan.commands().next().map(|c| c.command) {
                    Some(Command::Precharge { .. }) => stats.row_conflicts += 1,
                    Some(Command::Activate { .. }) => stats.row_misses += 1,
                    _ => stats.row_hits += 1,
                }
                stats.switches += u64::from(
                    self.state
                        .last_direction
                        .replace(direction)
                        .is_some_and(|previous| previous != direction),
                );
                match direction {
                    Direction::Read => stats.read_bursts += 1,
                    Direction::Write => stats.write_bursts += 1,
                }
                stats.wait_ticks = wait_ticks;
                stats.service_ticks = service_ticks;
                plan.commit();
                self.next_burst_at = next_burst_at;
                self.bus_state = direction;
                self.bus_next = next_bus_next;
                self.reads_this_time = reads_this_time;
                self.writes_this_time = writes_this_time;
                match direction {
                    Direction::Read => {
                        let entry = self
                            .state
                            .read_queue
                            .remove(selected_index)
                            .expect("selected read candidate is in the read queue");
                        self.state.device_ready.push(Reverse(Scheduled {
                            at: data_ready_at,
                            seq: ready_seq,
                            value: entry.parent,
                        }));
                        self.state.next_seq = next_sequence.expect("read sequence staged");
                    }
                    Direction::Write => {
                        self.state
                            .write_queue
                            .remove(selected_index)
                            .expect("selected write candidate is in the write queue");
                        self.state.write_data_end.push(Reverse(data_ready_at));
                        write_buffer_released = true;
                    }
                }
                self.state.request_event = Some(next_request);
            }

            let read_slot_free = self.state.read_bursts < self.settings.read_buffer.get();
            let write_slot_free = self.state.write_queue.len() < self.settings.write_buffer.get();
            let parent_slot_free =
                self.state.parent_count < self.settings.max_parent_requests.get();
            for (pending, released, available) in [
                (
                    &mut self.state.read_retry,
                    read_buffer_released,
                    read_slot_free,
                ),
                (
                    &mut self.state.write_retry,
                    write_buffer_released,
                    write_slot_free,
                ),
            ] {
                let Some(wait) = pending else { continue };
                if released || (parent_slot_released && wait.parent_blocked) {
                    if available && parent_slot_free {
                        *pending = None;
                        retry = true;
                    } else {
                        wait.parent_blocked = !parent_slot_free;
                    }
                }
            }
        }

        if self.state.request_event.is_none()
            && self.pending() == 0
            && self.state.parent_count == 0
            && self.state.read_queue.is_empty()
            && self.state.write_queue.is_empty()
            && self.state.device_ready.is_empty()
            && self.state.write_data_end.is_empty()
            && !self.state.draining
        {
            self.sleep_ranks(last_tick.unwrap_or(now))?;
        }

        self.device.advance(now);
        self.update_power_statistics();
        Ok(Advance {
            due,
            #[cfg(test)]
            commands,
            retry,
        })
    }

    fn update_power_statistics(&mut self) {
        let snapshot = self.config.snapshot();
        let timing = snapshot.timing;
        let power = snapshot.power;
        let ticks_per_second = snapshot.ticks_per_second;
        let activations = self.device.activations();
        let precharges = self.device.precharges();
        let active_ticks = self.device.active_ticks();
        let precharge_ticks = self.device.precharge_ticks();
        let read_bursts = self.device.reads();
        let write_bursts = self.device.writes();
        let refreshes = self.device.refreshes();
        let (active_powerdown_ticks, precharge_powerdown_ticks, self_refresh_ticks) = {
            let stats = &self.state.stats;
            (
                stats.active_powerdown_ticks,
                stats.precharge_powerdown_ticks,
                stats.self_refresh_ticks,
            )
        };
        let activation_energy_pj = domain_energy_pj(
            [
                power.idd0_ma[0].saturating_sub(power.idd3n_ma[0]),
                power.idd0_ma[1].saturating_sub(power.idd3n_ma[1]),
            ],
            power.voltage_mv,
            u128::from(timing.t_ras.0) * u128::from(activations),
            ticks_per_second,
        );
        let precharge_energy_pj = domain_energy_pj(
            [
                power.idd0_ma[0].saturating_sub(power.idd2n_ma[0]),
                power.idd0_ma[1].saturating_sub(power.idd2n_ma[1]),
            ],
            power.voltage_mv,
            u128::from(timing.t_rp.0) * u128::from(precharges),
            ticks_per_second,
        );
        let read_energy_pj = domain_energy_pj(
            [
                power.idd4r_ma[0].saturating_sub(power.idd3n_ma[0]),
                power.idd4r_ma[1].saturating_sub(power.idd3n_ma[1]),
            ],
            power.voltage_mv,
            u128::from(timing.t_burst.0) * u128::from(read_bursts),
            ticks_per_second,
        );
        let write_energy_pj = domain_energy_pj(
            [
                power.idd4w_ma[0].saturating_sub(power.idd3n_ma[0]),
                power.idd4w_ma[1].saturating_sub(power.idd3n_ma[1]),
            ],
            power.voltage_mv,
            u128::from(timing.t_burst.0) * u128::from(write_bursts),
            ticks_per_second,
        );
        let refresh_energy_pj = domain_energy_pj(
            [
                power.idd5_ma[0].saturating_sub(power.idd3n_ma[0]),
                power.idd5_ma[1].saturating_sub(power.idd3n_ma[1]),
            ],
            power.voltage_mv,
            u128::from(timing.t_rfc.0) * u128::from(refreshes),
            ticks_per_second,
        );
        let background_energy_pj = [
            (power.idd3n_ma, active_ticks),
            (power.idd2n_ma, precharge_ticks),
            (power.idd3p_ma, active_powerdown_ticks),
            (power.idd2p_ma, precharge_powerdown_ticks),
            (power.idd6_ma, self_refresh_ticks),
        ]
        .into_iter()
        .map(|(current, ticks)| {
            domain_energy_pj(
                current,
                power.voltage_mv,
                u128::from(ticks),
                ticks_per_second,
            )
        })
        .fold(0u64, u64::saturating_add);
        let energy_pj = [
            activation_energy_pj,
            precharge_energy_pj,
            read_energy_pj,
            write_energy_pj,
            refresh_energy_pj,
            background_energy_pj,
        ]
        .into_iter()
        .fold(0u64, u64::saturating_add);
        let total_ticks = [
            active_ticks,
            precharge_ticks,
            active_powerdown_ticks,
            precharge_powerdown_ticks,
            self_refresh_ticks,
        ]
        .into_iter()
        .fold(0u64, u64::saturating_add);
        let average_power_uw = if total_ticks == 0 {
            0
        } else {
            let numerator = u128::from(energy_pj) * u128::from(ticks_per_second);
            let denominator = u128::from(total_ticks) * 1_000_000;
            u64::try_from(numerator / denominator).unwrap_or(u64::MAX)
        };
        let stats = &mut self.state.stats;
        stats.activations = activations;
        stats.precharges = precharges;
        stats.active_ticks = active_ticks;
        stats.precharge_ticks = precharge_ticks;
        stats.activation_energy_pj = activation_energy_pj;
        stats.precharge_energy_pj = precharge_energy_pj;
        stats.read_energy_pj = read_energy_pj;
        stats.write_energy_pj = write_energy_pj;
        stats.refresh_energy_pj = refresh_energy_pj;
        stats.background_energy_pj = background_energy_pj;
        stats.energy_pj = energy_pj;
        stats.average_power_uw = average_power_uw;
    }
    pub(crate) fn next_wake(&self) -> Option<Tick> {
        let mut next = self.state.request_event;
        for (rank, refresh) in self.refreshes.iter().enumerate() {
            if self.power_states[rank] == PowerState::SelfRefresh {
                continue;
            }
            if let Some(at) = refresh.event_at() {
                next = Some(next.map_or(at, |tick| tick.min(at)));
            }
        }
        if let Some(Reverse(ready)) = self.state.device_ready.peek() {
            next = Some(next.map_or(ready.at, |tick| tick.min(ready.at)));
        }
        if let Some(Reverse(host)) = self.state.host_due.peek() {
            next = Some(next.map_or(host.at, |tick| tick.min(host.at)));
        }
        if let Some(Reverse(at)) = self.state.write_data_end.peek() {
            next = Some(next.map_or(*at, |tick| tick.min(*at)));
        }
        next
    }

    pub(crate) fn statistics(&self) -> &Statistics {
        &self.state.stats
    }

    pub(crate) fn pending(&self) -> usize {
        self.state.parent_count
            + self.state.write_queue.len()
            + self.state.write_data_end.len()
            + self.refreshes.iter().map(Refresh::pending).sum::<usize>()
    }
}

pub(crate) struct Admission<'a, Payload> {
    forwarded: usize,
    state: &'a mut ControllerState<Payload>,
    fragments: Vec<Fragment>,
    now: Tick,
    reply: Option<HostReply>,
}

impl<Payload> Admission<'_, Payload> {
    pub(crate) fn commit(self, id: TargetRequestId, payload: Payload) {
        let Self {
            state,
            fragments,
            now,
            reply,
            forwarded,
        } = self;
        state.stats.reads += 1;
        state.stats.forwarded += forwarded as u64;
        if let Some(reply) = reply {
            state.schedule_ready_parent(id, payload, reply);
            return;
        }
        let burst_count = fragments.len();
        let parent = Parent {
            id,
            payload,
            kind: ParentKind::Read {
                remaining: burst_count,
            },
        };
        let slot = state.insert_parent(parent);
        for fragment in fragments {
            state.read_queue.push_back(QueuedRead {
                parent: slot,
                burst: fragment.burst(Direction::Read),
                accepted: fragment.accepted,
                priority: fragment.priority,
            });
        }
        state.read_bursts += burst_count;
        state.stats.peak_read_buffer = state.stats.peak_read_buffer.max(state.read_bursts as u64);
        if state.request_event.is_none() {
            state.request_event = Some(now);
        }
    }
}

pub(crate) struct WriteAdmission<'a, Payload> {
    state: &'a mut ControllerState<Payload>,
    fragments: Vec<Fragment>,
    now: Tick,
    reply: HostReply,
}

impl<Payload> WriteAdmission<'_, Payload> {
    pub(crate) fn commit(self, id: TargetRequestId, payload: Payload) {
        let Self {
            state,
            fragments,
            now,
            reply,
        } = self;
        state.stats.writes += 1;
        state.schedule_ready_parent(id, payload, reply);
        for fragment in fragments {
            if let Some(queued) = state
                .write_queue
                .iter_mut()
                .find(|queued| queued.decoded.burst == fragment.decoded.burst)
            {
                queued.priority = queued.priority.max(fragment.priority);
                state.stats.merged += 1;
            } else {
                state.write_queue.push_back(fragment);
            }
        }
        state.stats.peak_write_buffer = state
            .stats
            .peak_write_buffer
            .max(state.write_queue.len() as u64);
        if state.request_event.is_none() {
            state.request_event = Some(now);
        }
    }
}

fn split_fragments(
    config: &Config,
    address: PhysicalAddress,
    size: usize,
    capacity: usize,
    accepted: Tick,
    priority: u8,
) -> Result<Vec<Fragment>, AdmissionError> {
    if size == 0 {
        return Err(AdmissionError::Fault(Fault::ZeroSize));
    }
    let size = u64::try_from(size).map_err(|_| AdmissionError::Fault(Fault::AddressOverflow))?;
    let end = address
        .0
        .checked_add(size)
        .ok_or(AdmissionError::Fault(Fault::AddressOverflow))?;
    let burst_bytes = config.snapshot().geometry.burst_bytes;
    let mut fragments = Vec::new();
    let mut cursor = address.0;
    while cursor < end {
        if fragments.len() == capacity {
            let at_least_bursts = capacity
                .checked_add(1)
                .ok_or(AdmissionError::Fault(Fault::AddressOverflow))?;
            return Err(AdmissionError::RequestExceedsBuffer {
                at_least_bursts,
                capacity,
            });
        }
        let decoded = config
            .decode(PhysicalAddress(cursor))
            .map_err(AdmissionError::Fault)?;
        let burst_end = decoded
            .burst
            .0
            .checked_add(burst_bytes)
            .ok_or(AdmissionError::Fault(Fault::AddressOverflow))?;
        let fragment_end = end.min(burst_end);
        debug_assert_eq!(cursor, decoded.burst.0 + u64::from(decoded.byte_in_burst));
        debug_assert!(fragment_end > cursor);
        fragments.push(Fragment {
            accepted,
            start: PhysicalAddress(cursor),
            end: PhysicalAddress(fragment_end),
            decoded,
            priority,
        });
        cursor = fragment_end;
    }
    Ok(fragments)
}

fn checked_add(base: Tick, delta: Tick) -> Option<Tick> {
    base.0.checked_add(delta.0).map(Tick)
}

fn energy_pj(current_ma: u64, voltage_mv: u64, ticks: u128, ticks_per_second: u64) -> u64 {
    if current_ma == 0 || voltage_mv == 0 || ticks == 0 || ticks_per_second == 0 {
        return 0;
    }
    let numerator = u128::from(current_ma) * u128::from(voltage_mv) * ticks * 1_000_000;
    u64::try_from(numerator / u128::from(ticks_per_second)).unwrap_or(u64::MAX)
}

fn domain_energy_pj(
    current_ma: [u64; 2],
    voltage_mv: [u64; 2],
    ticks: u128,
    ticks_per_second: u64,
) -> u64 {
    energy_pj(current_ma[0], voltage_mv[0], ticks, ticks_per_second).saturating_add(energy_pj(
        current_ma[1],
        voltage_mv[1],
        ticks,
        ticks_per_second,
    ))
}

#[cfg(test)]
mod tests;
