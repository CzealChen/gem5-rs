use super::config::{Config, DecodedAddress, QosPolicyState, QosPriority, RankSlot, RequestorId};
use super::power::PowerModel;
use super::qos::{QosPolicy, build_policy, restore_policy};
use super::refresh::Refresh;
use super::scheduler::choose_with_policy;
mod settings;
#[cfg(test)]
use super::timing::PreparedCommand;
use super::timing::{Burst, Command, Device, Direction};
use crate::address::PhysicalAddress;
use crate::clock::Tick;
use crate::memory::{Fault, TargetRequestId};
pub use settings::ControllerSettings;
use std::cmp::{Ordering, Reverse};
use std::collections::{BinaryHeap, VecDeque};
use std::num::NonZeroUsize;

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
    priority: QosPriority,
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
    priority: QosPriority,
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

#[derive(Clone, Debug)]
struct ChannelState {
    read_queue: VecDeque<QueuedRead>,
    write_queue: VecDeque<Fragment>,
    last_direction: Option<Direction>,
    request_event: Option<Tick>,
    next_burst_at: Tick,
    bus_state: Direction,
    bus_next: Direction,
    reads_this_time: usize,
    writes_this_time: usize,
}

impl ChannelState {
    fn new(next_burst_at: Tick) -> Self {
        Self {
            read_queue: VecDeque::new(),
            write_queue: VecDeque::new(),
            last_direction: None,
            request_event: None,
            next_burst_at,
            bus_state: Direction::Read,
            bus_next: Direction::Read,
            reads_this_time: 0,
            writes_this_time: 0,
        }
    }

    fn from_checkpoint(checkpoint: ChannelCheckpoint) -> Self {
        Self {
            read_queue: VecDeque::new(),
            write_queue: VecDeque::new(),
            last_direction: checkpoint.last_direction,
            request_event: None,
            next_burst_at: checkpoint.next_burst_at,
            bus_state: checkpoint.bus_state,
            bus_next: checkpoint.bus_next,
            reads_this_time: checkpoint.reads_this_time,
            writes_this_time: checkpoint.writes_this_time,
        }
    }

    fn checkpoint(&self) -> ChannelCheckpoint {
        ChannelCheckpoint {
            last_direction: self.last_direction,
            next_burst_at: self.next_burst_at,
            bus_state: self.bus_state,
            bus_next: self.bus_next,
            reads_this_time: self.reads_this_time,
            writes_this_time: self.writes_this_time,
        }
    }
}

#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
struct ChannelCheckpoint {
    last_direction: Option<Direction>,
    next_burst_at: Tick,
    bus_state: Direction,
    bus_next: Direction,
    reads_this_time: usize,
    writes_this_time: usize,
}

struct ControllerState<Payload> {
    stats: Statistics,
    device_ready: BinaryHeap<Reverse<Scheduled<usize>>>,
    host_due: BinaryHeap<Reverse<Scheduled<usize>>>,
    channels: Vec<ChannelState>,
    write_data_end: BinaryHeap<Reverse<Tick>>,
    parent_slots: Vec<Option<Parent<Payload>>>,
    parent_count: usize,
    read_bursts: usize,
    next_seq: u64,
    read_retry: Option<RetryWait>,
    write_retry: Option<RetryWait>,
    draining: bool,
}

impl<Payload> Default for ControllerState<Payload> {
    fn default() -> Self {
        Self {
            stats: Statistics::default(),
            device_ready: BinaryHeap::new(),
            host_due: BinaryHeap::new(),
            channels: Vec::new(),
            write_data_end: BinaryHeap::new(),
            parent_slots: Vec::new(),
            parent_count: 0,
            read_bursts: 0,
            next_seq: 0,
            read_retry: None,
            write_retry: None,
            draining: false,
        }
    }
}

impl<Payload> ControllerState<Payload> {
    fn read_queue_len(&self) -> usize {
        self.channels
            .iter()
            .map(|channel| channel.read_queue.len())
            .sum()
    }

    fn write_queue_len(&self) -> usize {
        self.channels
            .iter()
            .map(|channel| channel.write_queue.len())
            .sum()
    }

    fn next_request_event(&self) -> Option<Tick> {
        self.channels
            .iter()
            .filter_map(|channel| channel.request_event)
            .min()
    }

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
    ranks: Vec<ControllerRankState>,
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
    power: PowerModel,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
enum PowerState {
    #[default]
    Awake,
    ActivePowerdown,
    PrechargePowerdown,
    SelfRefresh,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct ControllerRankState {
    refresh: Refresh,
    power: PowerState,
    power_tick: Tick,
}

#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) struct ControllerCheckpoint {
    device: Device,
    stats: Statistics,
    next_seq: u64,
    ranks: Vec<ControllerRankState>,
    channels: Vec<ChannelCheckpoint>,
    qos_policy: QosPolicyState,
}

impl<Payload> Controller<Payload> {
    fn require_drained(&self) -> Result<(), String> {
        let state = &self.state;
        if self.pending() != 0
            || state.draining
            || state
                .channels
                .iter()
                .any(|channel| !channel.read_queue.is_empty() || !channel.write_queue.is_empty())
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
            next_seq: state.next_seq,
            ranks: self.ranks.clone(),
            channels: state
                .channels
                .iter()
                .map(ChannelState::checkpoint)
                .collect(),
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
        if saved.ranks.len() != self.ranks.len() {
            return Err("DRAM rank state count mismatch".into());
        }
        if saved.channels.len() != self.state.channels.len() {
            return Err("DRAM channel state count mismatch".into());
        }
        restore_contents()?;
        self.device = saved.device;
        self.state = ControllerState {
            stats: saved.stats,
            next_seq: saved.next_seq,
            channels: saved
                .channels
                .into_iter()
                .map(ChannelState::from_checkpoint)
                .collect(),
            ..ControllerState::default()
        };
        self.ranks = saved.ranks;
        self.qos_policy = restore_policy(&saved.qos_policy, self.qos_priorities);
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
        let ranks = (0..total_ranks)
            .map(|_| {
                Ok(ControllerRankState {
                    refresh: Refresh::new(start_tick, &timing)?,
                    power: PowerState::Awake,
                    power_tick: Tick(0),
                })
            })
            .collect::<Result<Vec<_>, String>>()?;
        let state = ControllerState {
            channels: (0..snapshot.geometry.channels)
                .map(|_| ChannelState::new(next_burst_at))
                .collect(),
            ..ControllerState::default()
        };
        let power = PowerModel::new(snapshot.power, timing, snapshot.ticks_per_second);
        Ok(Self {
            config,
            device,
            settings,
            response,
            read_device_latency,
            state,
            ranks,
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
            power,
        })
    }

    #[cfg(test)]
    pub(crate) fn admit_read(
        &mut self,
        now: Tick,
        address: PhysicalAddress,
        size: usize,
    ) -> Result<Option<Admission<'_, Payload>>, AdmissionError> {
        self.admit_read_with_requestor(now, address, size, QosPriority(0), RequestorId(0))
    }

    pub(crate) fn admit_read_with_requestor(
        &mut self,
        now: Tick,
        address: PhysicalAddress,
        size: usize,
        priority: QosPriority,
        requestor: RequestorId,
    ) -> Result<Option<Admission<'_, Payload>>, AdmissionError> {
        let capacity = self.settings.read_buffer.get();
        let fragments = split_fragments(&self.config, address, size, capacity, now)?;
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
            !self
                .state
                .channels
                .iter()
                .flat_map(|channel| channel.write_queue.iter())
                .any(|write| {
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
        self.admit_write_with_requestor(now, address, size, QosPriority(0), RequestorId(0))
    }

    pub(crate) fn admit_write_with_requestor(
        &mut self,
        now: Tick,
        address: PhysicalAddress,
        size: usize,
        priority: QosPriority,
        requestor: RequestorId,
    ) -> Result<Option<WriteAdmission<'_, Payload>>, AdmissionError> {
        let capacity = self.settings.write_buffer.get();
        let fragments = split_fragments(&self.config, address, size, capacity, now)?;
        let remaining = capacity.checked_sub(self.state.write_queue_len()).ok_or(
            AdmissionError::RequestExceedsBuffer {
                at_least_bursts: self.state.write_queue_len(),
                capacity,
            },
        )?;
        let parent_blocked = self.state.parent_count >= self.settings.max_parent_requests.get();
        if parent_blocked || fragments.len() > remaining {
            if !parent_blocked {
                let next = now.0.checked_add(1).ok_or(AdmissionError::Overflow)?;
                for channel in &mut self.state.channels {
                    if channel.request_event.is_none() {
                        channel.request_event = Some(Tick(next));
                    }
                }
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
        let power_pending = self
            .ranks
            .iter()
            .any(|rank| rank.power != PowerState::Awake);
        for index in 0..self.state.channels.len() {
            if self.state.channels[index].request_event.is_none()
                && (power_pending || self.channel_arbitration_pending(index))
            {
                self.state.channels[index].request_event = Some(now);
            }
        }
        Ok(())
    }

    fn writes_ready(&self, channel_index: usize) -> bool {
        let channel = &self.state.channels[channel_index];
        !channel.write_queue.is_empty()
            && (self.state.draining
                || self
                    .state
                    .write_retry
                    .is_some_and(|wait| !wait.parent_blocked)
                || channel.write_queue.len() > self.settings.write_low_threshold.get())
    }

    fn clamp_priority(&self, priority: QosPriority) -> QosPriority {
        QosPriority(
            priority
                .0
                .min(u8::try_from(self.qos_priorities.saturating_sub(1)).unwrap_or(u8::MAX)),
        )
    }

    fn channel_arbitration_pending(&self, channel_index: usize) -> bool {
        let channel = &self.state.channels[channel_index];
        !channel.read_queue.is_empty()
            || self.writes_ready(channel_index)
            || (channel.bus_state == Direction::Write && !channel.write_queue.is_empty())
    }

    fn select_burst(
        &self,
        channel_index: usize,
        direction: Direction,
        tick: Tick,
        selection_min: Tick,
    ) -> Result<Option<usize>, String> {
        let channel = &self.state.channels[channel_index];
        let candidates: Vec<(usize, Burst, QosPriority)> = match direction {
            Direction::Read => channel
                .read_queue
                .iter()
                .enumerate()
                .filter(|(_, entry)| {
                    self.ranks[self.device.rank_of(entry.burst.bank).index()]
                        .refresh
                        .is_idle()
                })
                .map(|(index, entry)| (index, entry.burst, entry.priority))
                .collect(),
            Direction::Write => channel
                .write_queue
                .iter()
                .enumerate()
                .filter(|(_, fragment)| {
                    self.ranks[self.device.rank_of(fragment.decoded.bank).index()]
                        .refresh
                        .is_idle()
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
        let candidates: Vec<(usize, Burst, QosPriority)> = candidates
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
        let channel = self.device.channel_of_rank(RankSlot(rank as u32));
        let queues = &self.state.channels[channel];
        queues
            .read_queue
            .iter()
            .any(|entry| self.device.rank_of(entry.burst.bank).index() == rank)
            || queues
                .write_queue
                .iter()
                .any(|fragment| self.device.rank_of(fragment.decoded.bank).index() == rank)
    }

    fn wake_rank(&mut self, rank: usize, tick: Tick) -> Result<(), String> {
        let state = self.ranks[rank].power;
        if state == PowerState::Awake {
            return Ok(());
        }
        let delay = if state == PowerState::SelfRefresh {
            self.t_xs
        } else {
            self.t_xp
        };
        let wake_allowed = checked_add(self.ranks[rank].power_tick, self.tck)
            .ok_or_else(|| format!("DRAM wake-up tick overflow at rank {rank}"))?;
        let wake_tick = Tick(tick.0.max(wake_allowed.0));
        self.device
            .wake_rank(RankSlot(rank as u32), wake_tick, delay)
            .map_err(|error| format!("DRAM wake timing failed: {error:?}"))?;
        let elapsed = wake_tick
            .0
            .checked_sub(self.ranks[rank].power_tick.0)
            .ok_or_else(|| format!("DRAM low-power duration underflow at rank {rank}"))?;
        match state {
            PowerState::Awake => unreachable!(),
            PowerState::ActivePowerdown => self.state.stats.active_powerdown_ticks += elapsed,
            PowerState::PrechargePowerdown => {
                self.state.stats.precharge_powerdown_ticks += elapsed;
            }
            PowerState::SelfRefresh => {
                self.state.stats.self_refresh_ticks += elapsed;
                self.ranks[rank].refresh.restore_idle(wake_tick);
            }
        }
        self.ranks[rank].power = PowerState::Awake;
        self.ranks[rank].power_tick = wake_tick;
        self.device
            .resume_energy_rank(RankSlot(rank as u32), wake_tick);
        Ok(())
    }

    fn sleep_ranks(&mut self, tick: Tick) -> Result<(), String> {
        if !self.powerdown || self.state.draining {
            return Ok(());
        }
        for rank in 0..self.ranks.len() {
            if self.ranks[rank].power != PowerState::Awake {
                continue;
            }
            let open = self
                .device
                .rank_has_open_bank(RankSlot(rank as u32))
                .map_err(|error| format!("DRAM power state rank lookup failed: {error:?}"))?;
            self.ranks[rank].power = if open {
                PowerState::ActivePowerdown
            } else {
                PowerState::PrechargePowerdown
            };
            self.ranks[rank].power_tick = tick;
            self.device.pause_energy_rank(RankSlot(rank as u32), tick);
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
                && self.state.read_queue_len() == 0
                && self.state.write_queue_len() == 0
                && self.state.device_ready.is_empty()
                && self.state.write_data_end.is_empty()
                && self.state.next_request_event().is_none()
                && !self.state.draining;
            if self.powerdown {
                for rank in 0..self.ranks.len() {
                    if self.ranks[rank].power != PowerState::Awake
                        && (self.state.draining || self.rank_has_queued_work(rank))
                    {
                        self.wake_rank(rank, tick)?;
                    }
                }
                if global_idle {
                    for rank in 0..self.ranks.len() {
                        if self.ranks[rank].power == PowerState::PrechargePowerdown
                            && self.ranks[rank].refresh.is_idle()
                            && self.ranks[rank]
                                .refresh
                                .event_at()
                                .is_some_and(|at| at.0 <= tick.0)
                        {
                            let elapsed = tick
                                .0
                                .checked_sub(self.ranks[rank].power_tick.0)
                                .ok_or_else(|| {
                                    format!("DRAM low-power duration underflow at rank {rank}")
                                })?;
                            self.state.stats.precharge_powerdown_ticks += elapsed;
                            self.ranks[rank].power = PowerState::SelfRefresh;
                            self.ranks[rank].power_tick = tick;
                        }
                    }
                }
                for rank in 0..self.ranks.len() {
                    if !matches!(
                        self.ranks[rank].power,
                        PowerState::Awake | PowerState::SelfRefresh
                    ) && self.ranks[rank]
                        .refresh
                        .event_at()
                        .is_some_and(|at| at.0 <= tick.0)
                    {
                        self.wake_rank(rank, tick)?;
                    }
                }
            }
            for rank in 0..self.ranks.len() {
                if self.ranks[rank].power != PowerState::SelfRefresh {
                    self.ranks[rank].refresh.prepare_if_due(tick);
                }
            }
            for rank in 0..self.ranks.len() {
                if let Some(due) = self.ranks[rank].refresh.waiting_to_start() {
                    let plan = self
                        .device
                        .prepare_refresh_rank(tick, RankSlot(rank as u32))
                        .map_err(|error| format!("DRAM refresh preparation failed: {error:?}"))?;
                    let next_refresh = self.ranks[rank]
                        .refresh
                        .started(due, plan.completion_at())?;
                    self.state.stats.refreshes += 1;
                    self.state.stats.refresh_ticks += plan.completion_at().0 - due.0;
                    #[cfg(test)]
                    commands.extend(plan.commands());
                    plan.commit();
                    self.ranks[rank].refresh = next_refresh;
                } else if self.ranks[rank].refresh.finish_if_done(tick) {
                    let channel = self.device.channel_of_rank(RankSlot(rank as u32));
                    if self.state.channels[channel].request_event.is_none()
                        && self.channel_arbitration_pending(channel)
                    {
                        self.state.channels[channel].request_event = Some(tick);
                    }
                }
            }

            for channel in 0..self.state.channels.len() {
                if self.state.channels[channel].request_event == Some(tick)
                    && self.schedule_channel(
                        channel,
                        tick,
                        #[cfg(test)]
                        &mut commands,
                    )?
                {
                    write_buffer_released = true;
                }
            }

            let read_slot_free = self.state.read_bursts < self.settings.read_buffer.get();
            let write_slot_free = self.state.write_queue_len() < self.settings.write_buffer.get();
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

        if self.state.next_request_event().is_none()
            && self.pending() == 0
            && self.state.parent_count == 0
            && self.state.read_queue_len() == 0
            && self.state.write_queue_len() == 0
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

    fn schedule_channel(
        &mut self,
        channel_index: usize,
        tick: Tick,
        #[cfg(test)] commands: &mut Vec<PreparedCommand>,
    ) -> Result<bool, String> {
        let mut released_write = false;
        while self.state.channels[channel_index].request_event == Some(tick) {
            let switched = {
                let channel = &self.state.channels[channel_index];
                channel.bus_state != channel.bus_next
            };
            let (mut reads_this_time, mut writes_this_time) = {
                let channel = &self.state.channels[channel_index];
                (channel.reads_this_time, channel.writes_this_time)
            };
            if switched {
                match self.state.channels[channel_index].bus_state {
                    Direction::Read => reads_this_time = 0,
                    Direction::Write => writes_this_time = 0,
                }
            }
            let mut direction = self.state.channels[channel_index].bus_next;
            if direction == Direction::Read
                && self.state.channels[channel_index].read_queue.is_empty()
                && self.writes_ready(channel_index)
            {
                direction = Direction::Write;
                reads_this_time = 0;
            }
            let empty = match direction {
                Direction::Read => self.state.channels[channel_index].read_queue.is_empty(),
                Direction::Write => self.state.channels[channel_index].write_queue.is_empty(),
            };
            if empty {
                let channel = &mut self.state.channels[channel_index];
                channel.bus_state = direction;
                channel.reads_this_time = reads_this_time;
                channel.writes_this_time = writes_this_time;
                channel.request_event = None;
                break;
            }
            let turning = switched || self.state.channels[channel_index].bus_state != direction;
            let gap = if turning {
                match direction {
                    Direction::Read => self.write_to_read_gap.0,
                    Direction::Write => self.read_to_write_gap.0,
                }
            } else {
                0
            };
            let next_burst_at = self.state.channels[channel_index].next_burst_at;
            let selection_min = Tick(
                next_burst_at
                    .0
                    .checked_add(gap)
                    .ok_or_else(|| format!("DRAM selection tick overflow at {}", next_burst_at.0))?
                    .max(tick.0),
            );
            let Some(selected_index) =
                self.select_burst(channel_index, direction, tick, selection_min)?
            else {
                self.state.channels[channel_index].request_event = None;
                break;
            };
            let (burst, accepted) = match direction {
                Direction::Read => {
                    let entry = self.state.channels[channel_index].read_queue[selected_index];
                    (entry.burst, entry.accepted)
                }
                Direction::Write => {
                    let fragment = &self.state.channels[channel_index].write_queue[selected_index];
                    (fragment.burst(direction), fragment.accepted)
                }
            };
            let burst_min_column = Tick(next_burst_at.0.max(tick.0));
            let (got_more_hits, got_bank_conflict) = match direction {
                Direction::Read => {
                    let mut hits = false;
                    let mut conflict = false;
                    for (index, entry) in self.state.channels[channel_index]
                        .read_queue
                        .iter()
                        .enumerate()
                    {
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
                    for (index, fragment) in self.state.channels[channel_index]
                        .write_queue
                        .iter()
                        .enumerate()
                    {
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
                    let read_queue_after = self.state.channels[channel_index]
                        .read_queue
                        .len()
                        .checked_sub(1)
                        .ok_or_else(|| "DRAM read queue accounting underflow".to_string())?;
                    let switch_to_writes = self.state.channels[channel_index].write_queue.len()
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
                    let write_queue_after = self.state.channels[channel_index]
                        .write_queue
                        .len()
                        .checked_sub(1)
                        .ok_or_else(|| "DRAM write queue accounting underflow".to_string())?;
                    let below_threshold = write_queue_after
                        < self
                            .settings
                            .write_low_threshold
                            .get()
                            .saturating_sub(self.settings.min_writes_per_switch);
                    let switch_to_reads = write_queue_after == 0
                        || (below_threshold && !self.state.draining)
                        || (!self.state.channels[channel_index].read_queue.is_empty()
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
            let previous = self.state.channels[channel_index]
                .last_direction
                .replace(direction);
            stats.switches += u64::from(previous.is_some_and(|previous| previous != direction));
            match direction {
                Direction::Read => stats.read_bursts += 1,
                Direction::Write => stats.write_bursts += 1,
            }
            stats.wait_ticks = wait_ticks;
            stats.service_ticks = service_ticks;
            plan.commit();
            {
                let channel = &mut self.state.channels[channel_index];
                channel.next_burst_at = next_burst_at;
                channel.bus_state = direction;
                channel.bus_next = next_bus_next;
                channel.reads_this_time = reads_this_time;
                channel.writes_this_time = writes_this_time;
            }
            match direction {
                Direction::Read => {
                    let entry = self.state.channels[channel_index]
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
                    self.state.channels[channel_index]
                        .write_queue
                        .remove(selected_index)
                        .expect("selected write candidate is in the write queue");
                    self.state.write_data_end.push(Reverse(data_ready_at));
                    released_write = true;
                }
            }
            self.state.channels[channel_index].request_event = Some(next_request);
        }
        Ok(released_write)
    }

    fn update_power_statistics(&mut self) {
        let usage = self.device.power_usage();
        self.power.update(&mut self.state.stats, usage);
    }

    pub(crate) fn next_wake(&self) -> Option<Tick> {
        let mut next = self.state.next_request_event();
        for rank in &self.ranks {
            if rank.power == PowerState::SelfRefresh {
                continue;
            }
            if let Some(at) = rank.refresh.event_at() {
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
            + self.state.write_queue_len()
            + self.state.write_data_end.len()
            + self
                .ranks
                .iter()
                .map(|rank| rank.refresh.pending())
                .sum::<usize>()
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
            let channel = fragment.decoded.channel.0 as usize;
            state.channels[channel].read_queue.push_back(QueuedRead {
                parent: slot,
                burst: fragment.burst(Direction::Read),
                accepted: fragment.accepted,
                priority: fragment.priority,
            });
            if state.channels[channel].request_event.is_none() {
                state.channels[channel].request_event = Some(now);
            }
        }
        state.read_bursts += burst_count;
        state.stats.peak_read_buffer = state.stats.peak_read_buffer.max(state.read_bursts as u64);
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
            let channel = fragment.decoded.channel.0 as usize;
            let queue = &mut state.channels[channel].write_queue;
            if let Some(queued) = queue
                .iter_mut()
                .find(|queued| queued.decoded.burst == fragment.decoded.burst)
            {
                queued.priority = queued.priority.max(fragment.priority);
                state.stats.merged += 1;
            } else {
                queue.push_back(fragment);
            }
            if state.channels[channel].request_event.is_none() {
                state.channels[channel].request_event = Some(now);
            }
        }
        state.stats.peak_write_buffer = state
            .stats
            .peak_write_buffer
            .max(state.write_queue_len() as u64);
    }
}

fn split_fragments(
    config: &Config,
    address: PhysicalAddress,
    size: usize,
    capacity: usize,
    accepted: Tick,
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
            priority: QosPriority(0),
        });
        cursor = fragment_end;
    }
    Ok(fragments)
}

fn checked_add(base: Tick, delta: Tick) -> Option<Tick> {
    base.0.checked_add(delta.0).map(Tick)
}

#[cfg(test)]
mod tests;
