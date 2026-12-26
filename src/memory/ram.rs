use super::atomic::StorageDomain;
use super::bandwidth::Bandwidth;
use super::dram::{AdmissionError, Config, Controller, ControllerSettings};
use super::fixed::FixedScheduler;
use super::store::RamStore;
use super::{
    Fault, MemoryTarget, Request, TargetCompletion, TargetContext, TargetRequestId, TargetSend,
};
use crate::clock::Tick;
use std::num::NonZeroU64;

enum TimingBackend {
    Fixed {
        bank_bytes: Option<usize>,
        latency: NonZeroU64,
        scheduler: FixedScheduler<TargetCompletion>,
    },
    Native(Box<Controller<TargetCompletion>>),
}

pub(crate) struct RamTarget {
    store: RamStore,
    timing: TimingBackend,
}

impl RamTarget {
    pub fn new(
        lane_capacities: &[usize],
        store: RamStore,
        bank_bytes: Option<usize>,
        latency: NonZeroU64,
    ) -> Result<Self, String> {
        Ok(Self {
            store,
            timing: TimingBackend::Fixed {
                bank_bytes,
                latency,
                scheduler: FixedScheduler::new(lane_capacities)?,
            },
        })
    }

    pub(crate) fn native(
        config: Config,
        settings: ControllerSettings,
        start_tick: Tick,
        domain: StorageDomain,
    ) -> Result<Self, String> {
        let snapshot = config.snapshot();
        let span = snapshot.aperture_end.0 - snapshot.aperture_start.0;
        let size = usize::try_from(span)
            .map_err(|_| format!("DRAM aperture of {span} bytes is too large"))?;
        let timing =
            TimingBackend::Native(Box::new(Controller::new(config, settings, start_tick)?));
        Ok(Self {
            store: RamStore::new(size, domain)?,
            timing,
        })
    }

    pub fn with_pacing(
        self,
        issue_interval: Tick,
        bandwidth: Option<Bandwidth>,
    ) -> Result<Self, String> {
        let Self { store, timing } = self;
        let timing = match timing {
            TimingBackend::Fixed {
                bank_bytes,
                latency,
                scheduler,
            } => TimingBackend::Fixed {
                bank_bytes,
                latency,
                scheduler: scheduler.with_pacing(issue_interval, bandwidth),
            },
            TimingBackend::Native(_) => {
                return Err(
                    "fixed issue pacing cannot be applied to the native DRAM timing backend".into(),
                );
            }
        };
        Ok(Self { store, timing })
    }

    fn fixed_lane(
        bank_bytes: Option<usize>,
        offset: usize,
        request: &Request,
    ) -> Result<usize, Fault> {
        if !request
            .address
            .0
            .is_multiple_of(request.operation.size() as u64)
        {
            return Err(Fault::Misaligned);
        }
        Ok(bank_bytes.map_or(0, |stripe| offset / stripe % 2))
    }

    fn native_alignment(request: &Request) -> Result<(), Fault> {
        let atomic = matches!(
            request.operation,
            super::Operation::Atomic { .. }
                | super::Operation::CompareExchange { .. }
                | super::Operation::PageTableRead
        );
        if atomic
            && !request
                .address
                .0
                .is_multiple_of(request.operation.size() as u64)
        {
            return Err(Fault::Misaligned);
        }
        Ok(())
    }
}

fn admission_failure(error: AdmissionError) -> Result<TargetSend, String> {
    match error {
        AdmissionError::Fault(fault) => Ok(TargetSend::Fault(fault)),
        AdmissionError::RequestExceedsBuffer { .. } => {
            Ok(TargetSend::Fault(Fault::RequestTooLarge))
        }
        AdmissionError::Overflow => Err("DRAM admission tick overflow".into()),
    }
}

impl MemoryTarget for RamTarget {
    fn atomic_latency(&self) -> Option<Tick> {
        match &self.timing {
            TimingBackend::Fixed { latency, .. } => Some(Tick(latency.get())),
            TimingBackend::Native(_) => None,
        }
    }

    fn supports_checkpoint(&self) -> bool {
        true
    }

    fn save_target(&self) -> Result<super::TargetState, String> {
        Ok(super::TargetState(match &self.timing {
            TimingBackend::Fixed { scheduler, .. } => {
                super::TargetContents::Ram(scheduler.save()?, self.store.save())
            }
            TimingBackend::Native(controller) => {
                super::TargetContents::Native(Box::new(controller.save()?), self.store.save())
            }
        }))
    }

    fn restore_target(&mut self, state: super::TargetState) -> Result<(), String> {
        match (&mut self.timing, state.0) {
            (TimingBackend::Fixed { scheduler, .. }, super::TargetContents::Ram(timing, image)) => {
                scheduler.restore(timing, || self.store.restore(image))
            }
            (TimingBackend::Native(controller), super::TargetContents::Native(saved, image)) => {
                controller.restore(*saved, || self.store.restore(image))
            }
            _ => Err("RAM checkpoint backend mismatch".into()),
        }
    }

    fn ram_slice(&self, offset: usize, len: usize) -> Option<&[u8]> {
        self.store.slice(offset, len)
    }

    fn validate(&self, offset: usize, request: &Request) -> Result<(), Fault> {
        match &self.timing {
            TimingBackend::Fixed { bank_bytes, .. } => {
                Self::fixed_lane(*bank_bytes, offset, request).map(|_| ())
            }
            TimingBackend::Native(_) => Self::native_alignment(request),
        }
    }

    fn earliest_send(&self, now: Tick) -> Result<Tick, String> {
        match &self.timing {
            TimingBackend::Fixed { scheduler, .. } => Ok(scheduler.earliest_send(now)),
            TimingBackend::Native(_) => Ok(now),
        }
    }

    fn try_send(
        &mut self,
        id: TargetRequestId,
        offset: usize,
        request: &Request,
        ctx: &mut TargetContext,
    ) -> Result<TargetSend, String> {
        match &mut self.timing {
            TimingBackend::Fixed {
                bank_bytes,
                latency,
                scheduler,
            } => {
                let lane = match Self::fixed_lane(*bank_bytes, offset, request) {
                    Ok(lane) => lane,
                    Err(fault) => return Ok(TargetSend::Fault(fault)),
                };
                let now = ctx.now();
                let latency = latency.get();
                let bytes = request.operation.size() as u64;
                let Some(admission) = scheduler.preflight(lane, now, latency, bytes, ctx)? else {
                    return Ok(TargetSend::Rejected);
                };
                let completion = TargetCompletion::Respond(self.store.apply(offset, request)?);
                scheduler.commit(admission, id, completion, ctx);
                Ok(TargetSend::Accepted)
            }
            TimingBackend::Native(controller) => {
                if let Err(fault) = Self::native_alignment(request) {
                    return Ok(TargetSend::Fault(fault));
                }
                let now = ctx.now();
                let size = request.operation.size();
                let requestor = crate::memory::dram::RequestorId(
                    request.initiator.unwrap_or(request.source) as u64,
                );
                let outcome = if request.operation.carries_write_data() {
                    match controller.admit_write_with_requestor(
                        now,
                        request.address,
                        size,
                        crate::memory::dram::QosPriority(request.priority),
                        requestor,
                    ) {
                        Ok(Some(admission)) => {
                            let response = self.store.apply(offset, request)?;
                            admission.commit(id, TargetCompletion::Respond(response));
                            TargetSend::Accepted
                        }
                        Ok(None) => TargetSend::Rejected,
                        Err(error) => return admission_failure(error),
                    }
                } else {
                    match controller.admit_read_with_requestor(
                        now,
                        request.address,
                        size,
                        crate::memory::dram::QosPriority(request.priority),
                        requestor,
                    ) {
                        Ok(Some(admission)) => {
                            let response = self.store.apply(offset, request)?;
                            admission.commit(id, TargetCompletion::Respond(response));
                            TargetSend::Accepted
                        }
                        Ok(None) => TargetSend::Rejected,
                        Err(error) => return admission_failure(error),
                    }
                };
                if let Some(next) = controller.next_wake() {
                    ctx.wake_at(next);
                }
                Ok(outcome)
            }
        }
    }

    fn advance(&mut self, ctx: &mut TargetContext) -> Result<(), String> {
        match &mut self.timing {
            TimingBackend::Fixed { scheduler, .. } => {
                scheduler.advance(ctx, |ctx, id, completion| ctx.complete(id, completion));
                Ok(())
            }
            TimingBackend::Native(controller) => {
                let advance = controller.advance(ctx.now())?;
                for (id, payload) in advance.due {
                    ctx.complete(id, payload);
                }
                if advance.retry {
                    ctx.notify_retry();
                }
                if let Some(next) = controller.next_wake() {
                    ctx.wake_at(next);
                }
                Ok(())
            }
        }
    }

    fn native_dram_statistics(&self) -> Option<&super::dram::Statistics> {
        match &self.timing {
            TimingBackend::Native(controller) => Some(controller.statistics()),
            TimingBackend::Fixed { .. } => None,
        }
    }

    fn pending_work(&self) -> usize {
        match &self.timing {
            TimingBackend::Fixed { scheduler, .. } => scheduler.pending(),
            TimingBackend::Native(controller) => controller.pending(),
        }
    }

    fn initialize(&mut self, offset: usize, data: &[u8]) -> Result<(), String> {
        self.store.initialize(offset, data)
    }

    fn start(&mut self, ctx: &mut TargetContext) -> Result<(), String> {
        if let TimingBackend::Native(controller) = &self.timing
            && let Some(next) = controller.next_wake()
        {
            ctx.wake_at(next);
        }
        Ok(())
    }

    fn end_drain(&mut self) {
        if let TimingBackend::Native(controller) = &mut self.timing {
            controller.end_drain();
        }
    }

    fn begin_drain(&mut self, ctx: &mut TargetContext) -> Result<(), String> {
        if let TimingBackend::Native(controller) = &mut self.timing {
            controller.begin_drain(ctx.now())?;
            if let Some(next) = controller.next_wake() {
                ctx.wake_at(next);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::address::PhysicalAddress;
    use crate::memory::atomic::StorageDomain;
    use crate::memory::dram::Config;
    use crate::memory::{AtomicKind, AtomicWidth, Operation, ResponseResult};
    use std::num::NonZeroUsize;

    fn native_config(ticks_per_second: u64) -> Config {
        Config::ddr4_2400_8x8(
            PhysicalAddress(0)..PhysicalAddress(1 << 20),
            ticks_per_second,
        )
        .unwrap()
    }

    fn native_settings() -> ControllerSettings {
        ControllerSettings {
            read_buffer: NonZeroUsize::new(4).unwrap(),
            write_buffer: NonZeroUsize::new(4).unwrap(),
            write_low_threshold: NonZeroUsize::new(2).unwrap(),
            write_high_threshold: NonZeroUsize::new(3).unwrap(),
            min_reads_per_switch: 1,
            min_writes_per_switch: 2,
            max_parent_requests: NonZeroUsize::new(4).unwrap(),
            scheduler: Default::default(),
            frontend_latency: Tick(10_000),
            backend_latency: Tick(10_000),
        }
    }

    fn native_target(start: Tick) -> RamTarget {
        native_target_with(start, native_settings())
    }

    fn native_target_with(start: Tick, settings: ControllerSettings) -> RamTarget {
        RamTarget::native(
            native_config(1_000_000_000_000),
            settings,
            start,
            StorageDomain::default(),
        )
        .unwrap()
    }

    fn small_write_settings() -> ControllerSettings {
        ControllerSettings {
            read_buffer: NonZeroUsize::new(2).unwrap(),
            write_buffer: NonZeroUsize::new(2).unwrap(),
            write_low_threshold: NonZeroUsize::new(1).unwrap(),
            write_high_threshold: NonZeroUsize::new(1).unwrap(),
            min_reads_per_switch: 1,
            min_writes_per_switch: 1,
            max_parent_requests: NonZeroUsize::new(8).unwrap(),
            scheduler: Default::default(),
            frontend_latency: Tick(10_000),
            backend_latency: Tick(10_000),
        }
    }

    fn atomic_request(id: u64, kind: AtomicKind, width: AtomicWidth, operand: u64) -> Request {
        request(
            id,
            Operation::Atomic {
                kind,
                width,
                operand,
            },
        )
    }

    fn cas_request(id: u64, expected: u64, replacement: u64) -> Request {
        request(
            id,
            Operation::CompareExchange {
                expected,
                replacement,
            },
        )
    }

    fn observed_u64(target: &RamTarget, offset: usize) -> u64 {
        let mut bytes = [0u8; 8];
        for (index, byte) in bytes.iter_mut().enumerate() {
            *byte = target.observe(offset + index).expect("observed byte");
        }
        u64::from_le_bytes(bytes)
    }

    #[test]
    fn native_start_publishes_refresh_and_cold_read_returns_snapshot() {
        let mut target = native_target(Tick(0));
        let mut ctx = TargetContext::new(Tick(0));
        target.start(&mut ctx).unwrap();
        assert_eq!(ctx.next_wake, Some(Tick(7_785_840)));
        assert!(ctx.completions.is_empty());
        assert_eq!(target.pending_work(), 0);

        target.initialize(0, &[0xab; 8]).unwrap();
        let mut ctx = TargetContext::new(Tick(0));
        assert_eq!(
            target
                .try_send(TargetRequestId(0), 0, &read_request(0, 8), &mut ctx)
                .unwrap(),
            TargetSend::Accepted
        );
        assert_eq!(ctx.next_wake, Some(Tick(0)));
        assert!(ctx.completions.is_empty());
        assert_eq!(target.pending_work(), 1);

        let mut ctx = TargetContext::new(Tick(0));
        target.advance(&mut ctx).unwrap();
        assert!(ctx.completions.is_empty());
        assert_eq!(ctx.next_wake, Some(Tick(3_332)));

        let mut ctx = TargetContext::new(Tick(3_332));
        target.advance(&mut ctx).unwrap();
        assert!(ctx.completions.is_empty());
        assert_eq!(ctx.next_wake, Some(Tick(45_812)));

        let mut ctx = TargetContext::new(Tick(45_812));
        target.advance(&mut ctx).unwrap();
        assert!(ctx.completions.is_empty());
        assert_eq!(ctx.next_wake, Some(Tick(65_812)));

        let mut ctx = TargetContext::new(Tick(65_812));
        target.advance(&mut ctx).unwrap();
        assert_eq!(ctx.completions.len(), 1);
        assert_eq!(ctx.completions[0].id, TargetRequestId(0));
        let TargetCompletion::Respond(ResponseResult::ReadData(data)) =
            &ctx.completions[0].completion
        else {
            panic!("expected read data");
        };
        assert_eq!(data.as_slice(), &[0xab; 8]);
        assert_eq!(ctx.next_wake, Some(Tick(7_785_840)));
        assert_eq!(target.pending_work(), 0);
    }

    #[test]
    fn native_backend_refuses_fixed_issue_pacing() {
        let error = native_target(Tick(0))
            .with_pacing(Tick(1), None)
            .err()
            .expect("native backend must refuse fixed pacing");
        assert!(error.contains("native"), "unexpected error: {error}");
    }

    #[test]
    fn native_write_ack_precedes_background_drain_without_redelivery() {
        let mut target = native_target(Tick(0));
        target.initialize(0, &[0x11; 8]).unwrap();

        let mut ctx = TargetContext::new(Tick(0));
        assert_eq!(
            target
                .try_send(
                    TargetRequestId(0),
                    0,
                    &write_request(0, &[0x22; 8]),
                    &mut ctx
                )
                .unwrap(),
            TargetSend::Accepted
        );
        assert_eq!(ctx.next_wake, Some(Tick(0)));
        assert!(ctx.completions.is_empty());
        assert_eq!(target.observe(0), Some(0x22));

        let mut ctx = TargetContext::new(Tick(0));
        target.advance(&mut ctx).unwrap();
        assert!(ctx.completions.is_empty());
        assert_eq!(ctx.next_wake, Some(Tick(10_000)));
        assert!(target.pending_work() > 0);

        let mut ctx = TargetContext::new(Tick(10_000));
        target.advance(&mut ctx).unwrap();
        assert_eq!(ctx.completions.len(), 1);
        assert_eq!(ctx.completions[0].id, TargetRequestId(0));
        assert!(matches!(
            &ctx.completions[0].completion,
            TargetCompletion::Respond(ResponseResult::WriteAck)
        ));
        assert!(target.pending_work() > 0);
        assert_eq!(ctx.next_wake, Some(Tick(7_785_840)));

        let mut ctx = TargetContext::new(Tick(10_000));
        target.begin_drain(&mut ctx).unwrap();
        assert_eq!(ctx.next_wake, Some(Tick(10_000)));

        let mut ctx = TargetContext::new(Tick(10_000));
        target.advance(&mut ctx).unwrap();
        assert!(ctx.completions.is_empty());
        assert_eq!(ctx.next_wake, Some(Tick(45_812)));
        assert!(target.pending_work() > 0);

        let mut ctx = TargetContext::new(Tick(45_812));
        target.advance(&mut ctx).unwrap();
        assert!(
            ctx.completions.is_empty(),
            "host ACK must not be redelivered"
        );
        assert_eq!(target.pending_work(), 0);
        assert_eq!(ctx.next_wake, Some(Tick(7_785_840)));
    }

    fn advance_until(
        target: &mut RamTarget,
        mut now: u64,
        wanted: TargetRequestId,
    ) -> (u64, Vec<(TargetRequestId, TargetCompletion)>) {
        let mut seen = Vec::new();
        for _ in 0..64 {
            let mut ctx = TargetContext::new(Tick(now));
            target.advance(&mut ctx).unwrap();
            let done = ctx.completions.iter().any(|event| event.id == wanted);
            seen.extend(
                ctx.completions
                    .into_iter()
                    .map(|event| (event.id, event.completion)),
            );
            if done {
                return (now, seen);
            }
            match ctx.next_wake {
                Some(next) if next.0 > now => now = next.0,
                _ => panic!("no future wake before completing request {}", wanted.0),
            }
        }
        panic!("request {} was not completed", wanted.0);
    }

    #[test]
    fn native_read_snapshot_survives_a_later_accepted_write() {
        let mut target = native_target(Tick(0));
        target.initialize(0, &[0x11; 8]).unwrap();

        let mut ctx = TargetContext::new(Tick(0));
        assert_eq!(
            target
                .try_send(TargetRequestId(0), 0, &read_request(0, 8), &mut ctx)
                .unwrap(),
            TargetSend::Accepted
        );
        let mut ctx = TargetContext::new(Tick(1));
        assert_eq!(
            target
                .try_send(
                    TargetRequestId(1),
                    0,
                    &write_request(1, &[0x22; 8]),
                    &mut ctx
                )
                .unwrap(),
            TargetSend::Accepted
        );
        assert_eq!(target.observe(0), Some(0x22));

        let (at, completions) = advance_until(&mut target, 1, TargetRequestId(0));
        assert_eq!(at, 65_812);
        let read = completions
            .into_iter()
            .find(|(id, _)| *id == TargetRequestId(0))
            .expect("read completion");
        let TargetCompletion::Respond(ResponseResult::ReadData(data)) = read.1 else {
            panic!("expected read data");
        };
        assert_eq!(data.as_slice(), &[0x11; 8]);
        assert_eq!(target.observe(0), Some(0x22));
    }

    #[test]
    fn native_amo_returns_old_value_at_frontend_and_keeps_write_background() {
        let mut target = native_target(Tick(0));
        target.initialize(0, &5u64.to_le_bytes()).unwrap();

        let mut ctx = TargetContext::new(Tick(0));
        assert_eq!(
            target
                .try_send(
                    TargetRequestId(0),
                    0,
                    &atomic_request(0, AtomicKind::Add, AtomicWidth::Double, 3),
                    &mut ctx
                )
                .unwrap(),
            TargetSend::Accepted
        );
        assert_eq!(ctx.next_wake, Some(Tick(0)));
        assert!(ctx.completions.is_empty());
        assert_eq!(observed_u64(&target, 0), 8);

        let mut ctx = TargetContext::new(Tick(0));
        target.advance(&mut ctx).unwrap();
        assert!(ctx.completions.is_empty());
        assert_eq!(ctx.next_wake, Some(Tick(10_000)));

        let mut ctx = TargetContext::new(Tick(10_000));
        target.advance(&mut ctx).unwrap();
        assert_eq!(ctx.completions.len(), 1);
        let TargetCompletion::Respond(ResponseResult::ReadData(data)) =
            &ctx.completions[0].completion
        else {
            panic!("expected atomic old value");
        };
        assert_eq!(data.as_slice(), &5u64.to_le_bytes());
        assert!(target.pending_work() > 0);

        let mut ctx = TargetContext::new(Tick(10_000));
        target.begin_drain(&mut ctx).unwrap();
        let mut ctx = TargetContext::new(Tick(10_000));
        target.advance(&mut ctx).unwrap();
        assert_eq!(ctx.next_wake, Some(Tick(45_812)));
        let mut ctx = TargetContext::new(Tick(45_812));
        target.advance(&mut ctx).unwrap();
        assert_eq!(target.pending_work(), 0);
    }

    #[test]
    fn native_compare_exchange_keeps_write_timing_for_success_and_failure() {
        let mut target = native_target(Tick(0));
        target.initialize(0, &8u64.to_le_bytes()).unwrap();

        let mut ctx = TargetContext::new(Tick(0));
        assert_eq!(
            target
                .try_send(TargetRequestId(0), 0, &cas_request(0, 8, 9), &mut ctx)
                .unwrap(),
            TargetSend::Accepted
        );
        assert_eq!(ctx.next_wake, Some(Tick(0)));
        assert_eq!(observed_u64(&target, 0), 9);

        let mut ctx = TargetContext::new(Tick(0));
        target.advance(&mut ctx).unwrap();
        let mut ctx = TargetContext::new(Tick(10_000));
        target.advance(&mut ctx).unwrap();
        let TargetCompletion::Respond(ResponseResult::ReadData(data)) =
            &ctx.completions[0].completion
        else {
            panic!("expected CAS old value");
        };
        assert_eq!(data.as_slice(), &8u64.to_le_bytes());
        assert!(target.pending_work() > 0);

        let mut target = native_target(Tick(0));
        target.initialize(0, &8u64.to_le_bytes()).unwrap();

        let mut ctx = TargetContext::new(Tick(0));
        assert_eq!(
            target
                .try_send(TargetRequestId(0), 0, &cas_request(0, 7, 9), &mut ctx)
                .unwrap(),
            TargetSend::Accepted
        );
        assert_eq!(observed_u64(&target, 0), 8);

        let mut ctx = TargetContext::new(Tick(0));
        target.advance(&mut ctx).unwrap();
        let mut ctx = TargetContext::new(Tick(10_000));
        target.advance(&mut ctx).unwrap();
        let TargetCompletion::Respond(ResponseResult::ReadData(data)) =
            &ctx.completions[0].completion
        else {
            panic!("expected failed CAS observed value");
        };
        assert_eq!(data.as_slice(), &8u64.to_le_bytes());
        assert_eq!(observed_u64(&target, 0), 8);
        assert!(target.pending_work() > 0);
    }

    #[test]
    fn native_store_conditional_returns_status_and_retains_write_timing() {
        let mut target = native_target(Tick(0));
        target.initialize(0, &0u64.to_le_bytes()).unwrap();

        let mut ctx = TargetContext::new(Tick(0));
        assert_eq!(
            target
                .try_send(
                    TargetRequestId(0),
                    0,
                    &atomic_request(0, AtomicKind::LoadReserved, AtomicWidth::Double, 0),
                    &mut ctx
                )
                .unwrap(),
            TargetSend::Accepted
        );
        let mut ctx = TargetContext::new(Tick(0));
        assert_eq!(
            target
                .try_send(
                    TargetRequestId(1),
                    0,
                    &atomic_request(1, AtomicKind::StoreConditional, AtomicWidth::Double, 0x55),
                    &mut ctx
                )
                .unwrap(),
            TargetSend::Accepted
        );
        assert_eq!(observed_u64(&target, 0), 0x55);

        let (at, completions) = advance_until(&mut target, 0, TargetRequestId(1));
        assert_eq!(at, 10_000);
        let conditional = completions
            .into_iter()
            .find(|(id, _)| *id == TargetRequestId(1))
            .expect("store conditional completion");
        let TargetCompletion::Respond(ResponseResult::ReadData(data)) = conditional.1 else {
            panic!("expected store conditional status");
        };
        assert_eq!(data.as_slice(), &0u64.to_le_bytes());
        assert!(target.pending_work() > 0);

        let mut target = native_target(Tick(0));
        target.initialize(0, &0u64.to_le_bytes()).unwrap();
        let mut ctx = TargetContext::new(Tick(0));
        assert_eq!(
            target
                .try_send(
                    TargetRequestId(0),
                    0,
                    &atomic_request(0, AtomicKind::StoreConditional, AtomicWidth::Double, 0x55),
                    &mut ctx
                )
                .unwrap(),
            TargetSend::Accepted
        );
        assert_eq!(observed_u64(&target, 0), 0);

        let (_, completions) = advance_until(&mut target, 0, TargetRequestId(0));
        let conditional = completions
            .into_iter()
            .find(|(id, _)| *id == TargetRequestId(0))
            .expect("failed store conditional completion");
        let TargetCompletion::Respond(ResponseResult::ReadData(data)) = conditional.1 else {
            panic!("expected store conditional status");
        };
        assert_eq!(data.as_slice(), &1u64.to_le_bytes());
        assert_eq!(observed_u64(&target, 0), 0);
        assert!(target.pending_work() > 0);
    }

    #[test]
    fn native_load_reserved_uses_the_read_path() {
        let mut target = native_target(Tick(0));
        target.initialize(0, &0x33u64.to_le_bytes()).unwrap();

        let mut ctx = TargetContext::new(Tick(0));
        assert_eq!(
            target
                .try_send(
                    TargetRequestId(0),
                    0,
                    &atomic_request(0, AtomicKind::LoadReserved, AtomicWidth::Double, 0),
                    &mut ctx
                )
                .unwrap(),
            TargetSend::Accepted
        );

        let mut ctx = TargetContext::new(Tick(0));
        target.advance(&mut ctx).unwrap();
        assert!(ctx.completions.is_empty());
        assert_eq!(ctx.next_wake, Some(Tick(3_332)));

        let (at, completions) = advance_until(&mut target, 3_332, TargetRequestId(0));
        assert_eq!(at, 65_812);
        let load = completions
            .into_iter()
            .find(|(id, _)| *id == TargetRequestId(0))
            .expect("load reserved completion");
        let TargetCompletion::Respond(ResponseResult::ReadData(data)) = load.1 else {
            panic!("expected load reserved data");
        };
        assert_eq!(data.as_slice(), &0x33u64.to_le_bytes());
        assert_eq!(target.pending_work(), 0);
    }

    #[test]
    fn native_rejected_store_conditional_keeps_bytes_and_reservation_for_retry() {
        let mut target = native_target_with(Tick(0), small_write_settings());
        target.initialize(0, &7u64.to_le_bytes()).unwrap();

        let mut ctx = TargetContext::new(Tick(0));
        assert_eq!(
            target
                .try_send(
                    TargetRequestId(0),
                    0,
                    &atomic_request(0, AtomicKind::LoadReserved, AtomicWidth::Double, 0),
                    &mut ctx
                )
                .unwrap(),
            TargetSend::Accepted
        );
        for (id, offset) in [(1u64, 8_192usize), (2, 16_384)] {
            let mut ctx = TargetContext::new(Tick(0));
            assert_eq!(
                target
                    .try_send(
                        TargetRequestId(id),
                        offset,
                        &write_at(id, offset as u64, &[0xaa; 8]),
                        &mut ctx
                    )
                    .unwrap(),
                TargetSend::Accepted
            );
        }

        let mut ctx = TargetContext::new(Tick(0));
        assert_eq!(
            target
                .try_send(
                    TargetRequestId(3),
                    0,
                    &atomic_request(3, AtomicKind::StoreConditional, AtomicWidth::Double, 0x42),
                    &mut ctx
                )
                .unwrap(),
            TargetSend::Rejected
        );
        assert_eq!(observed_u64(&target, 0), 7);
        assert!(ctx.completions.is_empty());

        let mut now = 0u64;
        let mut accepted = false;
        let mut notifications = 0usize;
        for _ in 0..256 {
            let mut advance = TargetContext::new(Tick(now));
            target.advance(&mut advance).unwrap();
            if advance.retry_ready {
                notifications += 1;
                let mut retry = TargetContext::new(Tick(now));
                match target
                    .try_send(
                        TargetRequestId(3),
                        0,
                        &atomic_request(3, AtomicKind::StoreConditional, AtomicWidth::Double, 0x42),
                        &mut retry,
                    )
                    .unwrap()
                {
                    TargetSend::Rejected => {}
                    TargetSend::Accepted => {
                        accepted = true;
                        break;
                    }
                    TargetSend::Fault(fault) => panic!("unexpected retry fault {fault:?}"),
                }
            }
            match advance.next_wake {
                Some(next) if next.0 > now => now = next.0,
                _ => break,
            }
        }
        assert!(
            notifications > 0,
            "advance must notify retry readiness before the request is retried"
        );
        assert!(
            accepted,
            "store conditional must be retried once capacity frees"
        );
        assert_eq!(observed_u64(&target, 0), 0x42);

        let (_, completions) = advance_until(&mut target, now, TargetRequestId(3));
        let conditional = completions
            .into_iter()
            .find(|(id, _)| *id == TargetRequestId(3))
            .expect("retried store conditional completion");
        let TargetCompletion::Respond(ResponseResult::ReadData(data)) = conditional.1 else {
            panic!("expected retried store conditional status");
        };
        assert_eq!(data.as_slice(), &0u64.to_le_bytes());
    }

    #[test]
    fn native_oversized_request_faults_without_side_effects() {
        let mut target = native_target(Tick(0));
        target.initialize(0, &[0x11; 8]).unwrap();

        let mut ctx = TargetContext::new(Tick(0));
        assert_eq!(
            target
                .try_send(TargetRequestId(0), 0, &read_request(0, 5 * 64), &mut ctx)
                .unwrap(),
            TargetSend::Fault(Fault::RequestTooLarge)
        );
        assert!(ctx.completions.is_empty());
        assert!(!ctx.retry_ready);
        assert_eq!(ctx.next_wake, None);
        assert_eq!(target.pending_work(), 0);
        assert_eq!(target.observe(0), Some(0x11));

        let mut ctx = TargetContext::new(Tick(0));
        assert_eq!(
            target
                .try_send(
                    TargetRequestId(1),
                    0,
                    &write_at(1, 0, &[0xaa; 5 * 64]),
                    &mut ctx
                )
                .unwrap(),
            TargetSend::Fault(Fault::RequestTooLarge)
        );
        assert!(ctx.completions.is_empty());
        assert!(!ctx.retry_ready);
        assert_eq!(ctx.next_wake, None);
        assert_eq!(target.pending_work(), 0);
        assert_eq!(target.observe(0), Some(0x11));
    }

    #[test]
    fn native_partial_cross_burst_read_and_write_are_accepted() {
        let mut target = native_target(Tick(0));
        target.initialize(0, &[0x11; 200]).unwrap();

        let mut ctx = TargetContext::new(Tick(0));
        assert_eq!(
            target
                .try_send(TargetRequestId(0), 3, &read_at(0, 3, 100), &mut ctx)
                .unwrap(),
            TargetSend::Accepted
        );
        assert_eq!(target.pending_work(), 1);

        let mut ctx = TargetContext::new(Tick(0));
        assert_eq!(
            target
                .try_send(
                    TargetRequestId(1),
                    5,
                    &write_at(1, 5, &[0x22; 100]),
                    &mut ctx
                )
                .unwrap(),
            TargetSend::Accepted
        );
        assert_eq!(target.observe(5), Some(0x22));

        let mut now = 0u64;
        let mut ctx = TargetContext::new(Tick(0));
        target.begin_drain(&mut ctx).unwrap();
        if let Some(next) = ctx.next_wake {
            now = next.0;
        }
        let mut completions: Vec<(TargetRequestId, TargetCompletion)> = ctx
            .completions
            .into_iter()
            .map(|event| (event.id, event.completion))
            .collect();
        for _ in 0..256 {
            let mut ctx = TargetContext::new(Tick(now));
            target.advance(&mut ctx).unwrap();
            completions.extend(
                ctx.completions
                    .into_iter()
                    .map(|event| (event.id, event.completion)),
            );
            if target.pending_work() == 0 {
                break;
            }
            match ctx.next_wake {
                Some(next) if next.0 >= now => now = next.0,
                _ => panic!("drain stalled with pending target work"),
            }
        }
        assert_eq!(
            target.pending_work(),
            0,
            "drain must leave no pending obligations"
        );

        let mut read_data = None;
        let mut read_responses = 0;
        let mut write_responses = 0;
        for (id, completion) in completions {
            match (id, completion) {
                (TargetRequestId(0), TargetCompletion::Respond(ResponseResult::ReadData(data))) => {
                    read_responses += 1;
                    read_data = Some(data);
                }
                (TargetRequestId(1), TargetCompletion::Respond(ResponseResult::WriteAck)) => {
                    write_responses += 1;
                }
                (id, _) => panic!("unexpected completion for request {}", id.0),
            }
        }
        assert_eq!(read_responses, 1, "read must complete exactly once");
        assert_eq!(write_responses, 1, "write must complete exactly once");
        assert_eq!(
            read_data.expect("read completion").as_slice(),
            &[0x11; 100],
            "read must return the snapshot captured before the overlapping write"
        );
        assert_eq!(target.observe(5), Some(0x22));
    }

    #[test]
    fn native_atomic_alignment_faults_before_mutation() {
        let mut target = native_target(Tick(0));
        target.initialize(0, &[0x11; 32]).unwrap();

        let mut ctx = TargetContext::new(Tick(0));
        assert_eq!(
            target
                .try_send(
                    TargetRequestId(0),
                    2,
                    &Request {
                        address: PhysicalAddress(2),
                        ..atomic_request(0, AtomicKind::Add, AtomicWidth::Double, 9)
                    },
                    &mut ctx
                )
                .unwrap(),
            TargetSend::Fault(Fault::Misaligned)
        );
        let mut ctx = TargetContext::new(Tick(0));
        assert_eq!(
            target
                .try_send(
                    TargetRequestId(1),
                    4,
                    &Request {
                        address: PhysicalAddress(4),
                        ..cas_request(1, 0x11, 0x22)
                    },
                    &mut ctx
                )
                .unwrap(),
            TargetSend::Fault(Fault::Misaligned)
        );
        let mut ctx = TargetContext::new(Tick(0));
        assert_eq!(
            target
                .try_send(
                    TargetRequestId(2),
                    1,
                    &Request {
                        address: PhysicalAddress(1),
                        ..request(2, Operation::PageTableRead)
                    },
                    &mut ctx
                )
                .unwrap(),
            TargetSend::Fault(Fault::Misaligned)
        );
        assert_eq!(target.pending_work(), 0);
        let bytes: Vec<_> = (0..32)
            .map(|offset| target.observe(offset).unwrap())
            .collect();
        assert_eq!(bytes, vec![0x11; 32]);
    }

    fn request(id: u64, operation: Operation) -> Request {
        Request {
            source: 0,
            initiator: Some(0),
            id,
            address: PhysicalAddress(0),
            operation,
            priority: 0,
        }
    }

    fn read_request(id: u64, size: usize) -> Request {
        request(id, Operation::Read { size })
    }

    fn write_request(id: u64, data: &[u8]) -> Request {
        request(
            id,
            Operation::Write {
                data: data.to_vec(),
            },
        )
    }

    fn write_at(id: u64, address: u64, data: &[u8]) -> Request {
        let mut request = write_request(id, data);
        request.address = PhysicalAddress(address);
        request
    }

    fn read_at(id: u64, address: u64, size: usize) -> Request {
        let mut request = read_request(id, size);
        request.address = PhysicalAddress(address);
        request
    }

    fn target(size: usize, capacity: usize, latency: u64) -> RamTarget {
        RamTarget::new(
            &[capacity],
            RamStore::new(size, StorageDomain::default()).unwrap(),
            None,
            NonZeroU64::new(latency).unwrap(),
        )
        .unwrap()
    }

    fn send(
        target: &mut RamTarget,
        id: u64,
        offset: usize,
        request: &Request,
        now: u64,
    ) -> TargetSend {
        let mut ctx = TargetContext::new(Tick(now));
        target
            .try_send(TargetRequestId(id), offset, request, &mut ctx)
            .unwrap()
    }

    #[test]
    fn incompatible_native_checkpoint_preserves_controller_and_contents() {
        use crate::memory::{TargetContents, TargetState};

        let mut source = native_target(Tick(0));
        source.initialize(0, &[42]).unwrap();
        assert_eq!(
            send(&mut source, 0, 0, &read_request(0, 1), 0),
            TargetSend::Accepted
        );
        source
            .advance(&mut TargetContext::new(Tick(100_000)))
            .unwrap();
        let TargetState(TargetContents::Native(saved, _)) = source.save_target().unwrap() else {
            unreachable!()
        };
        let mut restored = native_target(Tick(0));
        restored.initialize(0, &[11]).unwrap();
        let snapshot = |ram: &RamTarget| serde_json::to_vec(&ram.save_target().unwrap()).unwrap();
        let before = snapshot(&restored);
        let wrong_size = target(8, 1, 3).store.save();
        let invalid = TargetState(TargetContents::Native(saved, wrong_size));
        assert!(restored.restore_target(invalid).is_err());
        assert_eq!(snapshot(&restored), before);
        let incompatible = RamTarget::native(
            native_config(2_000_000_000_000),
            native_settings(),
            Tick(0),
            StorageDomain::default(),
        )
        .unwrap();
        assert!(
            restored
                .restore_target(incompatible.save_target().unwrap())
                .is_err()
        );
        assert_eq!(snapshot(&restored), before);
        restored
            .restore_target(source.save_target().unwrap())
            .unwrap();
        assert_eq!(snapshot(&restored), snapshot(&source));
    }

    #[test]
    fn native_restore_cannot_discard_an_accepted_request() {
        let saved = native_target(Tick(0)).save_target().unwrap();
        let mut active = native_target(Tick(0));
        active.initialize(0, &[11]).unwrap();
        assert_eq!(
            send(&mut active, 0, 0, &read_request(0, 1), 0),
            TargetSend::Accepted
        );
        assert!(active.restore_target(saved).is_err());
        assert_eq!(active.observe(0), Some(11));
        let mut ctx = TargetContext::new(Tick(100_000));
        active.advance(&mut ctx).unwrap();
        assert_eq!(ctx.completions.len(), 1);
        assert_eq!(ctx.completions[0].id, TargetRequestId(0));
        assert_eq!(active.pending_work(), 0);
    }

    #[test]
    fn drained_checkpoint_restores_sparse_memory_and_next_issue() {
        let make = || target(8195, 1, 3).with_pacing(Tick(20), None).unwrap();
        let mut original = make();
        original.initialize(8194, &[99]).unwrap();
        assert_eq!(
            send(&mut original, 1, 0, &write_request(1, &[42]), 5),
            TargetSend::Accepted
        );
        assert!(original.save_target().is_err());
        original.advance(&mut TargetContext::new(Tick(8))).unwrap();
        let encoded = serde_json::to_vec(&original.save_target().unwrap()).unwrap();
        let mut restored = make();
        restored.initialize(4096, &[11]).unwrap();
        restored
            .restore_target(serde_json::from_slice(&encoded).unwrap())
            .unwrap();
        assert_eq!(restored.earliest_send(Tick(8)).unwrap(), Tick(25));
        assert_eq!(restored.observe(0), Some(42));
        assert_eq!(restored.observe(4096), Some(0));
        assert_eq!(restored.observe(8194), Some(99));
        assert!(
            target(8192, 1, 3)
                .restore_target(original.save_target().unwrap())
                .is_err()
        );
    }

    #[test]
    fn accepted_write_is_visible_before_advance() {
        let mut target = target(8, 1, 10);
        assert_eq!(
            send(&mut target, 0, 0, &write_request(0, &[0xab]), 0),
            TargetSend::Accepted
        );
        assert_eq!(target.observe(0), Some(0xab));
    }

    #[test]
    fn accepted_read_snapshot_is_returned_after_a_later_write() {
        let mut target = target(8, 2, 10);
        target.initialize(0, &[0x11]).unwrap();

        assert_eq!(
            send(&mut target, 0, 0, &read_request(0, 1), 0),
            TargetSend::Accepted
        );
        assert_eq!(
            send(&mut target, 1, 0, &write_request(1, &[0x22]), 1),
            TargetSend::Accepted
        );
        assert_eq!(target.observe(0), Some(0x22));

        let mut ctx = TargetContext::new(Tick(10));
        target.advance(&mut ctx).unwrap();
        let completed: Vec<_> = ctx
            .completions
            .iter()
            .filter(|event| event.id == TargetRequestId(0))
            .collect();
        assert_eq!(completed.len(), 1);
        let TargetCompletion::Respond(ResponseResult::ReadData(data)) = &completed[0].completion
        else {
            panic!("expected read data");
        };
        assert_eq!(data.as_slice(), &[0x11]);
    }

    #[test]
    fn rejected_write_leaves_bytes_and_pending_unchanged() {
        let mut target = target(8, 1, 10);
        target.initialize(0, &[0x11]).unwrap();

        assert_eq!(
            send(&mut target, 0, 1, &read_request(0, 1), 0),
            TargetSend::Accepted
        );

        let mut ctx = TargetContext::new(Tick(1));
        assert_eq!(
            target
                .try_send(TargetRequestId(1), 0, &write_request(1, &[0x99]), &mut ctx)
                .unwrap(),
            TargetSend::Rejected
        );
        assert_eq!(target.observe(0), Some(0x11));
        assert_eq!(target.pending_work(), 1);
        assert!(ctx.completions.is_empty());
    }

    #[test]
    fn completion_overflow_is_rejected_before_bytes_or_capacity_change() {
        let mut target = target(8, 1, u64::MAX);
        target.initialize(0, &[0x11]).unwrap();

        let mut ctx = TargetContext::new(Tick(1));
        let error = target
            .try_send(TargetRequestId(0), 0, &write_request(0, &[0x99]), &mut ctx)
            .unwrap_err();
        assert!(error.contains("overflow"));
        assert_eq!(target.observe(0), Some(0x11));
        assert_eq!(target.pending_work(), 0);
    }

    #[test]
    fn issue_interval_overflow_is_rejected_before_bytes_or_capacity_change() {
        let mut target = RamTarget::new(
            &[2],
            RamStore::new(8, StorageDomain::default()).unwrap(),
            None,
            NonZeroU64::new(1).unwrap(),
        )
        .unwrap()
        .with_pacing(Tick(u64::MAX), None)
        .unwrap();
        target.initialize(0, &[0x11]).unwrap();

        let mut ctx = TargetContext::new(Tick(1));
        let error = target
            .try_send(TargetRequestId(0), 0, &write_request(0, &[0x99]), &mut ctx)
            .unwrap_err();
        assert!(error.contains("overflow"));
        assert_eq!(target.observe(0), Some(0x11));
        assert_eq!(target.pending_work(), 0);
    }

    #[test]
    fn initialization_rejects_out_of_bounds_without_partial_writes() {
        let mut target = target(4, 1, 10);
        target.initialize(0, &[1, 2, 3, 4]).unwrap();
        assert!(target.initialize(2, &[9, 9, 9]).is_err());
        let bytes: Vec<_> = (0..4)
            .map(|offset| target.observe(offset).unwrap())
            .collect();
        assert_eq!(bytes, [1, 2, 3, 4]);
    }
}
