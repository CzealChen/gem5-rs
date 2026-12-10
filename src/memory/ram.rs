use super::bandwidth::Bandwidth;
use super::fixed::FixedScheduler;
use super::store::RamStore;
use super::{
    Fault, MemoryTarget, Request, TargetCompletion, TargetContext, TargetRequestId, TargetSend,
};
use crate::clock::Tick;
use std::num::NonZeroU64;

pub(crate) struct RamTarget {
    store: RamStore,
    bank_bytes: Option<usize>,
    latency: NonZeroU64,
    scheduler: FixedScheduler<TargetCompletion>,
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
            bank_bytes,
            latency,
            scheduler: FixedScheduler::new(lane_capacities)?,
        })
    }

    pub fn with_pacing(self, issue_interval: Tick, bandwidth: Option<Bandwidth>) -> Self {
        Self {
            store: self.store,
            bank_bytes: self.bank_bytes,
            latency: self.latency,
            scheduler: self.scheduler.with_pacing(issue_interval, bandwidth),
        }
    }

    fn select_lane(&self, offset: usize, request: &Request) -> Result<usize, Fault> {
        if !request
            .address
            .0
            .is_multiple_of(request.operation.size() as u64)
        {
            return Err(Fault::Misaligned);
        }
        Ok(self.bank_bytes.map_or(0, |stripe| offset / stripe % 2))
    }
}

impl MemoryTarget for RamTarget {
    fn observe(&self, offset: usize) -> Option<u8> {
        self.store.observe(offset)
    }

    fn validate(&self, offset: usize, request: &Request) -> Result<(), Fault> {
        self.select_lane(offset, request).map(|_| ())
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
        let lane = match self.select_lane(offset, request) {
            Ok(lane) => lane,
            Err(fault) => return Ok(TargetSend::Fault(fault)),
        };
        let now = ctx.now();
        let latency = self.latency.get();
        let bytes = request.operation.size() as u64;
        let Some(admission) = self.scheduler.preflight(lane, now, latency, bytes, ctx)? else {
            return Ok(TargetSend::Rejected);
        };
        let completion = TargetCompletion::Respond(self.store.apply(offset, request)?);
        self.scheduler.commit(admission, id, completion, ctx);
        Ok(TargetSend::Accepted)
    }

    fn advance(&mut self, ctx: &mut TargetContext) -> Result<(), String> {
        self.scheduler
            .advance(ctx, |ctx, id, completion| ctx.complete(id, completion));
        Ok(())
    }

    fn pending_work(&self) -> usize {
        self.scheduler.pending()
    }

    fn initialize(&mut self, offset: usize, data: &[u8]) -> Result<(), String> {
        self.store.initialize(offset, data)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::address::PhysicalAddress;
    use crate::memory::atomic::StorageDomain;
    use crate::memory::{Operation, ResponseResult};

    fn request(id: u64, operation: Operation) -> Request {
        Request {
            source: 0,
            initiator: Some(0),
            id,
            address: PhysicalAddress(0),
            operation,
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
        .with_pacing(Tick(u64::MAX), None);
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
