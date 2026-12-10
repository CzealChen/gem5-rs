use super::bandwidth::Bandwidth;
use super::{
    Fault, MemoryTarget, Request, TargetCompletion, TargetContext, TargetRequestId, TargetSend,
};
use crate::clock::Tick;
use std::cmp::{Ordering, Reverse};
use std::collections::BinaryHeap;
use std::num::NonZeroU64;

pub trait FixedDevice {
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
    next_issue: Option<u64>,
    issue_interval: u64,
    bandwidth: Option<Bandwidth>,
    retry_armed: bool,
}

impl FixedLane {
    fn new(capacity: usize) -> Self {
        Self {
            capacity,
            occupied: 0,
            next_issue: Some(0),
            issue_interval: 0,
            bandwidth: None,
            retry_armed: false,
        }
    }
}

struct ScheduledCompletion {
    complete_at: u64,
    seq: u64,
    lane: usize,
    id: TargetRequestId,
    offset: usize,
    request: Request,
}

impl PartialEq for ScheduledCompletion {
    fn eq(&self, other: &Self) -> bool {
        (self.complete_at, self.seq) == (other.complete_at, other.seq)
    }
}

impl Eq for ScheduledCompletion {}

impl Ord for ScheduledCompletion {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.complete_at, self.seq).cmp(&(other.complete_at, other.seq))
    }
}

impl PartialOrd for ScheduledCompletion {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

pub struct FixedTarget<D> {
    lanes: Vec<FixedLane>,
    device: D,
    scheduled: BinaryHeap<Reverse<ScheduledCompletion>>,
    next_seq: u64,
}

impl<D: FixedDevice> FixedTarget<D> {
    pub fn new(lane_capacities: &[usize], device: D) -> Result<Self, String> {
        if lane_capacities.is_empty() || lane_capacities.contains(&0) {
            return Err("fixed target needs lanes with positive capacities".into());
        }
        Ok(Self {
            lanes: lane_capacities
                .iter()
                .copied()
                .map(FixedLane::new)
                .collect(),
            device,
            scheduled: BinaryHeap::new(),
            next_seq: 0,
        })
    }

    pub fn with_pacing(mut self, issue_interval: Tick, bandwidth: Option<Bandwidth>) -> Self {
        for lane in &mut self.lanes {
            lane.issue_interval = issue_interval.0;
            lane.bandwidth = bandwidth;
        }
        self
    }

    fn schedule_next_wake(&self, ctx: &mut TargetContext) -> Result<(), String> {
        let now = ctx.now().0;
        if let Some(Reverse(entry)) = self.scheduled.peek() {
            ctx.wake_at(Tick(entry.complete_at));
        }
        for lane in &self.lanes {
            if lane.retry_armed && lane.occupied < lane.capacity {
                let next_issue = lane.next_issue.ok_or("RAM issue tick overflow")?;
                if next_issue > now {
                    ctx.wake_at(Tick(next_issue));
                }
            }
        }
        Ok(())
    }
}

impl<D: FixedDevice> MemoryTarget for FixedTarget<D> {
    fn observe(&self, offset: usize) -> Option<u8> {
        self.device.observe(offset)
    }

    fn validate(&self, offset: usize, request: &Request) -> Result<(), Fault> {
        self.device.select_lane(offset, request).map(|_| ())
    }

    fn earliest_send(&self, now: Tick) -> Result<Tick, String> {
        let mut earliest: Option<u64> = None;
        for lane in &self.lanes {
            let next_issue = lane.next_issue.ok_or("RAM issue tick overflow")?;
            earliest = Some(match earliest {
                Some(current) => current.min(next_issue),
                None => next_issue,
            });
        }
        Ok(Tick(now.0.max(earliest.unwrap_or(0))))
    }

    fn try_send(
        &mut self,
        id: TargetRequestId,
        offset: usize,
        request: &Request,
        ctx: &mut TargetContext,
    ) -> Result<TargetSend, String> {
        let lane_idx = match self.device.select_lane(offset, request) {
            Ok(idx) => idx,
            Err(fault) => return Ok(TargetSend::Fault(fault)),
        };
        if lane_idx >= self.lanes.len() {
            return Err(format!("target selected unconfigured lane {lane_idx}"));
        }
        let now = ctx.now().0;
        let lane = &mut self.lanes[lane_idx];
        let next_issue = lane.next_issue.ok_or("RAM issue tick overflow")?;
        if lane.occupied >= lane.capacity || now < next_issue {
            lane.retry_armed = true;
            self.schedule_next_wake(ctx)?;
            return Ok(TargetSend::Rejected);
        }
        let latency = self
            .device
            .service_latency(Tick(now), offset, request)
            .get();
        let complete_at = now
            .checked_add(latency)
            .ok_or_else(|| format!("completion tick overflow at {now}"))?;
        lane.occupied += 1;
        if lane.issue_interval > 0 || lane.bandwidth.is_some() {
            let bytes = request.operation.size() as u64;
            let duration = lane
                .bandwidth
                .map(|rate| rate.duration(bytes))
                .transpose()?
                .unwrap_or(0)
                .max(lane.issue_interval);
            lane.next_issue = now.checked_add(duration);
        }
        self.device.on_accept(Tick(now), offset, request);
        let seq = self.next_seq;
        self.next_seq = seq
            .checked_add(1)
            .ok_or("target completion sequence exhausted")?;
        self.scheduled.push(Reverse(ScheduledCompletion {
            complete_at,
            seq,
            lane: lane_idx,
            id,
            offset,
            request: request.clone(),
        }));
        self.schedule_next_wake(ctx)?;
        Ok(TargetSend::Accepted)
    }

    fn advance(&mut self, ctx: &mut TargetContext) -> Result<(), String> {
        let now = ctx.now().0;
        while self
            .scheduled
            .peek()
            .is_some_and(|Reverse(entry)| entry.complete_at <= now)
        {
            let Reverse(entry) = self.scheduled.pop().unwrap();
            self.lanes[entry.lane].occupied -= 1;
            let completion = self
                .device
                .complete(Tick(now), entry.offset, &entry.request);
            ctx.complete(entry.id, completion);
            ctx.source_wakes.extend(self.device.take_source_wake());
        }
        let mut retry = false;
        for lane in &mut self.lanes {
            if lane.retry_armed && lane.occupied < lane.capacity {
                let next_issue = lane.next_issue.ok_or("RAM issue tick overflow")?;
                if now >= next_issue {
                    lane.retry_armed = false;
                    retry = true;
                }
            }
        }
        if retry {
            ctx.notify_retry();
        }
        self.schedule_next_wake(ctx)
    }

    fn pending_work(&self) -> usize {
        self.scheduled.len()
    }

    fn initialize(&mut self, offset: usize, data: &[u8]) -> Result<(), String> {
        self.device.initialize(offset, data)
    }
}
