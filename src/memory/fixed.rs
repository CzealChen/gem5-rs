use super::bandwidth::Bandwidth;
use super::{
    Fault, MemoryTarget, Request, TargetCompletion, TargetContext, TargetRequestId, TargetSend,
};
use crate::clock::Tick;
use std::cmp::{Ordering, Reverse};
use std::collections::BinaryHeap;
use std::num::NonZeroU64;

pub trait FixedDevice {
    fn checkpoint_source(&self) -> Option<super::SourceId> {
        None
    }
    fn save_device(&self) -> Result<super::DeviceState, String> {
        Err("device does not support checkpoints".into())
    }

    fn restore_device(&mut self, _state: super::DeviceState) -> Result<(), String> {
        Err("device does not support checkpoints".into())
    }

    fn observe(&self, _offset: usize) -> Option<u8> {
        None
    }

    fn select_lane(&self, offset: usize, request: &Request) -> Result<usize, Fault>;

    fn service_latency(&self, at: Tick, offset: usize, request: &Request) -> NonZeroU64;

    fn on_accept(&mut self, _at: Tick, _offset: usize, _request: &Request) {}

    fn complete(&mut self, at: Tick, offset: usize, request: &Request) -> TargetCompletion;

    fn take_source_wake(&mut self) -> Option<super::SourceId> {
        None
    }

    fn initialize(&mut self, _offset: usize, _data: &[u8]) -> Result<(), String> {
        Err("initialization requires a writable RAM target".into())
    }
}

struct FixedLane {
    capacity: usize,
    occupied: usize,
    next_issue: u64,
    issue_interval: u64,
    bandwidth: Option<Bandwidth>,
    retry_armed: bool,
}

impl FixedLane {
    fn new(capacity: usize) -> Self {
        Self {
            capacity,
            occupied: 0,
            next_issue: 0,
            issue_interval: 0,
            bandwidth: None,
            retry_armed: false,
        }
    }
}

struct ScheduledCompletion<T> {
    complete_at: u64,
    seq: u64,
    lane: usize,
    id: TargetRequestId,
    payload: T,
}

impl<T> PartialEq for ScheduledCompletion<T> {
    fn eq(&self, other: &Self) -> bool {
        (self.complete_at, self.seq) == (other.complete_at, other.seq)
    }
}

impl<T> Eq for ScheduledCompletion<T> {}

impl<T> Ord for ScheduledCompletion<T> {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.complete_at, self.seq).cmp(&(other.complete_at, other.seq))
    }
}

impl<T> PartialOrd for ScheduledCompletion<T> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

pub(crate) struct Admission {
    lane: usize,
    seq: u64,
    complete_at: u64,
    next_issue: u64,
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ScheduleState {
    next_seq: u64,
    next_issue: Vec<u64>,
}

pub(crate) struct FixedScheduler<Payload> {
    lanes: Vec<FixedLane>,
    scheduled: BinaryHeap<Reverse<ScheduledCompletion<Payload>>>,
    next_seq: u64,
}

impl<Payload> FixedScheduler<Payload> {
    pub(super) fn save(&self) -> Result<ScheduleState, String> {
        if !self.scheduled.is_empty()
            || self
                .lanes
                .iter()
                .any(|lane| lane.occupied != 0 || lane.retry_armed)
        {
            return Err("fixed target is not drained".into());
        }
        Ok(ScheduleState {
            next_seq: self.next_seq,
            next_issue: self.lanes.iter().map(|lane| lane.next_issue).collect(),
        })
    }

    pub(super) fn restore(
        &mut self,
        state: ScheduleState,
        restore_contents: impl FnOnce() -> Result<(), String>,
    ) -> Result<(), String> {
        if self.next_seq != 0 || state.next_issue.len() != self.lanes.len() {
            return Err("checkpoint requires a fresh scheduler with matching lanes".into());
        }
        restore_contents()?;
        self.next_seq = state.next_seq;
        for (lane, next) in self.lanes.iter_mut().zip(state.next_issue) {
            lane.next_issue = next;
        }
        Ok(())
    }

    pub(crate) fn new(lane_capacities: &[usize]) -> Result<Self, String> {
        if lane_capacities.is_empty() || lane_capacities.contains(&0) {
            return Err("fixed target needs lanes with positive capacities".into());
        }
        Ok(Self {
            lanes: lane_capacities
                .iter()
                .copied()
                .map(FixedLane::new)
                .collect(),
            scheduled: BinaryHeap::new(),
            next_seq: 0,
        })
    }

    pub(crate) fn with_pacing(
        mut self,
        issue_interval: Tick,
        bandwidth: Option<Bandwidth>,
    ) -> Self {
        for lane in &mut self.lanes {
            lane.issue_interval = issue_interval.0;
            lane.bandwidth = bandwidth;
        }
        self
    }

    pub(crate) fn earliest_send(&self, now: Tick) -> Tick {
        let earliest = self
            .lanes
            .iter()
            .map(|lane| lane.next_issue)
            .min()
            .unwrap_or(0);
        Tick(now.0.max(earliest))
    }

    pub(crate) fn preflight(
        &mut self,
        lane: usize,
        now: Tick,
        latency: u64,
        bytes: u64,
        ctx: &mut TargetContext,
    ) -> Result<Option<Admission>, String> {
        if lane >= self.lanes.len() {
            return Err(format!("target selected unconfigured lane {lane}"));
        }
        let capacity = self.lanes[lane].capacity;
        let occupied = self.lanes[lane].occupied;
        let next_issue = self.lanes[lane].next_issue;
        if occupied >= capacity || now.0 < next_issue {
            self.lanes[lane].retry_armed = true;
            self.schedule_next_wake(ctx);
            return Ok(None);
        }
        let complete_at = now
            .0
            .checked_add(latency)
            .ok_or_else(|| format!("completion tick overflow at {}", now.0))?;
        let duration = match self.lanes[lane].bandwidth {
            Some(rate) => rate.duration(bytes)?,
            None => 0,
        }
        .max(self.lanes[lane].issue_interval);
        let next_issue = now
            .0
            .checked_add(duration)
            .ok_or_else(|| format!("issue tick overflow at {}", now.0))?;
        let seq = self.next_seq;
        self.next_seq
            .checked_add(1)
            .ok_or("target completion sequence exhausted")?;
        Ok(Some(Admission {
            lane,
            seq,
            complete_at,
            next_issue,
        }))
    }

    pub(crate) fn commit(
        &mut self,
        admission: Admission,
        id: TargetRequestId,
        payload: Payload,
        ctx: &mut TargetContext,
    ) {
        let lane = &mut self.lanes[admission.lane];
        lane.occupied += 1;
        lane.next_issue = admission.next_issue;
        self.next_seq = admission.seq + 1;
        self.scheduled.push(Reverse(ScheduledCompletion {
            complete_at: admission.complete_at,
            seq: admission.seq,
            lane: admission.lane,
            id,
            payload,
        }));
        self.schedule_next_wake(ctx);
    }

    pub(crate) fn advance(
        &mut self,
        ctx: &mut TargetContext,
        mut on_due: impl FnMut(&mut TargetContext, TargetRequestId, Payload),
    ) {
        let now = ctx.now().0;
        while self
            .scheduled
            .peek()
            .is_some_and(|Reverse(entry)| entry.complete_at <= now)
        {
            let Reverse(entry) = self.scheduled.pop().unwrap();
            self.lanes[entry.lane].occupied -= 1;
            on_due(ctx, entry.id, entry.payload);
        }
        let mut retry = false;
        for lane in &mut self.lanes {
            if lane.retry_armed && lane.occupied < lane.capacity && now >= lane.next_issue {
                lane.retry_armed = false;
                retry = true;
            }
        }
        if retry {
            ctx.notify_retry();
        }
        self.schedule_next_wake(ctx);
    }

    pub(crate) fn pending(&self) -> usize {
        self.scheduled.len()
    }

    fn schedule_next_wake(&self, ctx: &mut TargetContext) {
        if let Some(Reverse(entry)) = self.scheduled.peek() {
            ctx.wake_at(Tick(entry.complete_at));
        }
        let now = ctx.now().0;
        for lane in &self.lanes {
            if lane.retry_armed && lane.occupied < lane.capacity && lane.next_issue > now {
                ctx.wake_at(Tick(lane.next_issue));
            }
        }
    }
}

struct FixedRequest {
    offset: usize,
    request: Request,
}

pub struct FixedTarget<D: FixedDevice> {
    device: D,
    scheduler: FixedScheduler<FixedRequest>,
}

impl<D: FixedDevice> FixedTarget<D> {
    pub fn new(lane_capacities: &[usize], device: D) -> Result<Self, String> {
        Ok(Self {
            device,
            scheduler: FixedScheduler::new(lane_capacities)?,
        })
    }

    pub fn with_pacing(self, issue_interval: Tick, bandwidth: Option<Bandwidth>) -> Self {
        Self {
            device: self.device,
            scheduler: self.scheduler.with_pacing(issue_interval, bandwidth),
        }
    }
}

impl<D: FixedDevice> MemoryTarget for FixedTarget<D> {
    fn checkpoint_source(&self) -> Option<super::SourceId> {
        self.device.checkpoint_source()
    }

    fn supports_checkpoint(&self) -> bool {
        true
    }

    fn save_target(&self) -> Result<super::TargetState, String> {
        Ok(super::TargetState(super::TargetContents::Device(
            self.scheduler.save()?,
            self.device.save_device()?,
        )))
    }

    fn restore_target(&mut self, state: super::TargetState) -> Result<(), String> {
        let super::TargetContents::Device(timing, device) = state.0 else {
            return Err("expected fixed device checkpoint".into());
        };
        self.scheduler
            .restore(timing, || self.device.restore_device(device))
    }

    fn observe(&self, offset: usize) -> Option<u8> {
        self.device.observe(offset)
    }

    fn validate(&self, offset: usize, request: &Request) -> Result<(), Fault> {
        self.device.select_lane(offset, request).map(|_| ())
    }

    fn earliest_send(&self, now: Tick) -> Result<Tick, String> {
        Ok(self.scheduler.earliest_send(now))
    }

    fn try_send(
        &mut self,
        id: TargetRequestId,
        offset: usize,
        request: &Request,
        ctx: &mut TargetContext,
    ) -> Result<TargetSend, String> {
        let lane = match self.device.select_lane(offset, request) {
            Ok(lane) => lane,
            Err(fault) => return Ok(TargetSend::Fault(fault)),
        };
        let now = ctx.now();
        let latency = self.device.service_latency(now, offset, request).get();
        let bytes = request.operation.size() as u64;
        let Some(admission) = self.scheduler.preflight(lane, now, latency, bytes, ctx)? else {
            return Ok(TargetSend::Rejected);
        };
        self.device.on_accept(now, offset, request);
        self.scheduler.commit(
            admission,
            id,
            FixedRequest {
                offset,
                request: request.clone(),
            },
            ctx,
        );
        Ok(TargetSend::Accepted)
    }

    fn advance(&mut self, ctx: &mut TargetContext) -> Result<(), String> {
        let Self { device, scheduler } = self;
        scheduler.advance(ctx, |ctx, id, payload| {
            let at = ctx.now();
            let completion = device.complete(at, payload.offset, &payload.request);
            ctx.complete(id, completion);
            ctx.source_wakes.extend(device.take_source_wake());
        });
        Ok(())
    }

    fn pending_work(&self) -> usize {
        self.scheduler.pending()
    }

    fn initialize(&mut self, offset: usize, data: &[u8]) -> Result<(), String> {
        self.device.initialize(offset, data)
    }
}
