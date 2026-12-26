use gem5rs::address::PhysicalAddress;
use gem5rs::clock::Tick;
use gem5rs::memory::{
    MemoryMount, MemoryTarget, Operation, PrivateComponent, Request, ResponseResult, RunLimits,
    Source, SourceAction, SourceEvent, SourceId, StopReason, System, TargetCompletion,
    TargetContext, TargetRequestId, TargetSend,
};
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, VecDeque};
use std::rc::Rc;

const LIMITS: RunLimits = RunLimits {
    events: 500,
    ticks: 500,
};

#[derive(Default)]
struct ScriptSource {
    actions: Vec<SourceAction>,
    received: Vec<(u64, u64, ResponseResult)>,
    pending_work: Rc<Cell<bool>>,
    pending_until_response: Option<u64>,
}

impl Source for ScriptSource {
    fn request_window(&self) -> std::num::NonZeroUsize {
        std::num::NonZeroUsize::new(self.actions.len().max(1)).unwrap()
    }

    fn has_pending_work(&self) -> bool {
        self.pending_work.get()
    }

    fn on_event(&mut self, at: u64, event: SourceEvent) -> Vec<SourceAction> {
        match event {
            SourceEvent::Wake => std::mem::take(&mut self.actions),
            SourceEvent::Response(response) => {
                self.received.push((at, response.id, response.result));
                if self.pending_until_response == Some(response.id) {
                    self.pending_work.set(false);
                }
                Vec::new()
            }
        }
    }
}

fn read(at: u64, id: u64, addr: u64, size: usize) -> SourceAction {
    SourceAction::Send {
        at,
        id,
        address: PhysicalAddress(addr),
        operation: Operation::Read { size },
    }
}

fn write(at: u64, id: u64, addr: u64, data: &[u8]) -> SourceAction {
    SourceAction::Send {
        at,
        id,
        address: PhysicalAddress(addr),
        operation: Operation::Write {
            data: data.to_vec(),
        },
    }
}

struct DelayedTarget {
    accepted: Rc<RefCell<Vec<(u64, SourceId)>>>,
    begin_drains: Rc<RefCell<Vec<u64>>>,
    pending: Vec<(u64, TargetRequestId)>,
}

impl MemoryTarget for DelayedTarget {
    fn try_send(
        &mut self,
        id: TargetRequestId,
        _offset: usize,
        request: &Request,
        ctx: &mut TargetContext,
    ) -> Result<TargetSend, String> {
        self.accepted
            .borrow_mut()
            .push((ctx.now().0, request.source));
        let done = ctx.now().0 + 10;
        self.pending.push((done, id));
        ctx.wake_at(Tick(done));
        Ok(TargetSend::Accepted)
    }

    fn advance(&mut self, ctx: &mut TargetContext) -> Result<(), String> {
        let now = ctx.now().0;
        let mut remaining = Vec::new();
        for (at, id) in std::mem::take(&mut self.pending) {
            if at <= now {
                ctx.complete(id, TargetCompletion::Respond(ResponseResult::WriteAck));
            } else {
                remaining.push((at, id));
            }
        }
        self.pending = remaining;
        if let Some(&(next, _)) = self.pending.iter().min_by_key(|(at, _)| *at) {
            ctx.wake_at(Tick(next));
        }
        Ok(())
    }

    fn pending_work(&self) -> usize {
        self.pending.len()
    }

    fn begin_drain(&mut self, ctx: &mut TargetContext) -> Result<(), String> {
        self.begin_drains.borrow_mut().push(ctx.now().0);
        Ok(())
    }
}

#[test]
fn out_of_order_async_target_matches_completions_by_stable_target_request_id() {
    struct ReorderingTarget {
        capacity: usize,
        latencies: VecDeque<u64>,
        in_flight: BTreeMap<(u64, u64), (TargetRequestId, u8)>,
        seq: u64,
        bytes: [u8; 16],
        retry_armed: bool,
    }

    impl MemoryTarget for ReorderingTarget {
        fn try_send(
            &mut self,
            id: TargetRequestId,
            offset: usize,
            request: &Request,
            ctx: &mut TargetContext,
        ) -> Result<TargetSend, String> {
            if self.in_flight.len() >= self.capacity {
                self.retry_armed = true;
                return Ok(TargetSend::Rejected);
            }
            let latency = self.latencies.pop_front().unwrap_or(1);
            let done_at = ctx.now().0 + latency;
            let seq = self.seq;
            self.seq += 1;
            let value = match &request.operation {
                Operation::Read { size: 1 } => self.bytes[offset] + (seq as u8),
                _ => return Ok(TargetSend::Fault(gem5rs::memory::Fault::InvalidMmioAccess)),
            };
            self.in_flight.insert((done_at, seq), (id, value));
            ctx.wake_at(Tick(done_at));
            Ok(TargetSend::Accepted)
        }

        fn advance(&mut self, ctx: &mut TargetContext) -> Result<(), String> {
            let now = ctx.now().0;
            let ready: Vec<_> = self
                .in_flight
                .range(..=(now, u64::MAX))
                .map(|(k, v)| (*k, *v))
                .collect();
            for (key, (id, value)) in ready {
                self.in_flight.remove(&key);
                ctx.complete(
                    id,
                    TargetCompletion::Respond(ResponseResult::ReadData(vec![value].into())),
                );
            }
            if self.retry_armed && self.in_flight.len() < self.capacity {
                self.retry_armed = false;
                ctx.notify_retry();
            }
            if let Some(&(next_tick, _)) = self.in_flight.keys().next() {
                ctx.wake_at(Tick(next_tick));
            }
            Ok(())
        }

        fn pending_work(&self) -> usize {
            self.in_flight.len()
        }
    }

    let mut source = ScriptSource {
        actions: vec![read(0, 10, 0, 1), read(0, 11, 0, 1), read(0, 12, 0, 1)],
        ..ScriptSource::default()
    };
    let target = ReorderingTarget {
        capacity: 2,
        latencies: VecDeque::from([12, 4, 3]),
        in_flight: BTreeMap::new(),
        seq: 0,
        bytes: [0x10; 16],
        retry_armed: false,
    };
    let mut system = System::new(vec![0]).unwrap();
    system
        .mount(MemoryMount::device(PhysicalAddress(0), 16, target))
        .unwrap();
    system.add_source(0, 0, &mut source).unwrap();
    let run = system.run(LIMITS).unwrap();

    assert_eq!(run.stop, StopReason::Idle);
    assert!(run.drain_complete);
    assert_eq!(
        source.received,
        vec![
            (4, 11, ResponseResult::ReadData(vec![0x11].into())),
            (7, 12, ResponseResult::ReadData(vec![0x12].into())),
            (12, 10, ResponseResult::ReadData(vec![0x10].into())),
        ]
    );
}

#[test]
fn synchronous_completion_in_try_send_is_deferred_to_event_kernel_without_reentrancy() {
    let in_try_send = Rc::new(Cell::new(false));
    let saw_reentrancy = Rc::new(Cell::new(false));

    struct SyncWriteTarget {
        in_try_send: Rc<Cell<bool>>,
    }

    impl MemoryTarget for SyncWriteTarget {
        fn try_send(
            &mut self,
            id: TargetRequestId,
            _offset: usize,
            _request: &Request,
            ctx: &mut TargetContext,
        ) -> Result<TargetSend, String> {
            self.in_try_send.set(true);
            ctx.complete(id, TargetCompletion::Respond(ResponseResult::WriteAck));
            self.in_try_send.set(false);
            Ok(TargetSend::Accepted)
        }

        fn advance(&mut self, _ctx: &mut TargetContext) -> Result<(), String> {
            Ok(())
        }

        fn pending_work(&self) -> usize {
            0
        }
    }

    struct CheckingSource {
        in_try_send: Rc<Cell<bool>>,
        saw_reentrancy: Rc<Cell<bool>>,
        delivered_at: Option<u64>,
    }

    impl Source for CheckingSource {
        fn on_event(&mut self, at: u64, event: SourceEvent) -> Vec<SourceAction> {
            if self.in_try_send.get() {
                self.saw_reentrancy.set(true);
            }
            match event {
                SourceEvent::Wake => vec![write(0, 1, 0, &[42])],
                SourceEvent::Response(response) => {
                    assert_eq!(response.id, 1);
                    assert_eq!(response.result, ResponseResult::WriteAck);
                    self.delivered_at = Some(at);
                    Vec::new()
                }
            }
        }
    }

    let mut source = CheckingSource {
        in_try_send: in_try_send.clone(),
        saw_reentrancy: saw_reentrancy.clone(),
        delivered_at: None,
    };
    let mut system = System::new(vec![0]).unwrap();
    system
        .mount(MemoryMount::device(
            PhysicalAddress(0),
            16,
            SyncWriteTarget { in_try_send },
        ))
        .unwrap();
    system.add_source(0, 0, &mut source).unwrap();
    let run = system.run(LIMITS).unwrap();

    assert!(!saw_reentrancy.get());
    assert_eq!(source.delivered_at, Some(1));
    assert_eq!(run.stop, StopReason::Idle);
    assert!(run.drain_complete);
}

#[test]
fn duplicate_and_unknown_target_completions_fail_protocol_validation() {
    struct DuplicateTarget {
        pending: Option<(u64, TargetRequestId)>,
    }

    impl MemoryTarget for DuplicateTarget {
        fn try_send(
            &mut self,
            id: TargetRequestId,
            _offset: usize,
            _request: &Request,
            ctx: &mut TargetContext,
        ) -> Result<TargetSend, String> {
            let done_at = ctx.now().0 + 2;
            self.pending = Some((done_at, id));
            ctx.wake_at(Tick(done_at));
            Ok(TargetSend::Accepted)
        }

        fn advance(&mut self, ctx: &mut TargetContext) -> Result<(), String> {
            if let Some((at, id)) = self.pending.take()
                && at <= ctx.now().0
            {
                ctx.complete(id, TargetCompletion::Respond(ResponseResult::WriteAck));
                ctx.complete(id, TargetCompletion::Respond(ResponseResult::WriteAck));
            }
            Ok(())
        }

        fn pending_work(&self) -> usize {
            usize::from(self.pending.is_some())
        }
    }

    let mut source = ScriptSource {
        actions: vec![write(0, 1, 0, &[1])],
        ..ScriptSource::default()
    };
    let mut system = System::new(vec![0]).unwrap();
    system
        .mount(MemoryMount::device(
            PhysicalAddress(0),
            16,
            DuplicateTarget { pending: None },
        ))
        .unwrap();
    system.add_source(0, 0, &mut source).unwrap();
    let err = system.run(LIMITS).unwrap_err();
    assert!(
        err.contains("duplicate") || err.contains("unknown"),
        "unexpected error: {err}"
    );

    struct UnknownIdTarget {
        pending: Option<(u64, TargetRequestId)>,
    }

    impl MemoryTarget for UnknownIdTarget {
        fn try_send(
            &mut self,
            id: TargetRequestId,
            _offset: usize,
            _request: &Request,
            ctx: &mut TargetContext,
        ) -> Result<TargetSend, String> {
            let done_at = ctx.now().0 + 2;
            self.pending = Some((done_at, id));
            ctx.wake_at(Tick(done_at));
            Ok(TargetSend::Accepted)
        }

        fn advance(&mut self, ctx: &mut TargetContext) -> Result<(), String> {
            if let Some((at, _)) = self.pending.take()
                && at <= ctx.now().0
            {
                ctx.complete(
                    TargetRequestId(999_999),
                    TargetCompletion::Respond(ResponseResult::WriteAck),
                );
            }
            Ok(())
        }

        fn pending_work(&self) -> usize {
            usize::from(self.pending.is_some())
        }
    }

    let mut source2 = ScriptSource {
        actions: vec![write(0, 1, 0, &[1])],
        ..ScriptSource::default()
    };
    let mut system2 = System::new(vec![0]).unwrap();
    system2
        .mount(MemoryMount::device(
            PhysicalAddress(0),
            16,
            UnknownIdTarget { pending: None },
        ))
        .unwrap();
    system2.add_source(0, 0, &mut source2).unwrap();
    let err2 = system2.run(LIMITS).unwrap_err();
    assert!(err2.contains("unknown"), "unexpected error: {err2}");
}

#[test]
fn periodic_refresh_wake_advances_while_active_but_does_not_prevent_idle_or_drain() {
    struct RefreshingTarget {
        period: u64,
        refreshes: Rc<RefCell<Vec<u64>>>,
        pending: Vec<(u64, TargetRequestId)>,
    }

    impl MemoryTarget for RefreshingTarget {
        fn try_send(
            &mut self,
            id: TargetRequestId,
            _offset: usize,
            _request: &Request,
            ctx: &mut TargetContext,
        ) -> Result<TargetSend, String> {
            let done_at = ctx.now().0 + 15;
            self.pending.push((done_at, id));
            ctx.wake_at(Tick(ctx.now().0 + self.period));
            ctx.wake_at(Tick(done_at));
            Ok(TargetSend::Accepted)
        }

        fn advance(&mut self, ctx: &mut TargetContext) -> Result<(), String> {
            let now = ctx.now().0;
            if now > 0 && now.is_multiple_of(self.period) {
                self.refreshes.borrow_mut().push(now);
            }
            let mut remaining = Vec::new();
            for (at, id) in std::mem::take(&mut self.pending) {
                if at <= now {
                    ctx.complete(id, TargetCompletion::Respond(ResponseResult::WriteAck));
                } else {
                    remaining.push((at, id));
                }
            }
            self.pending = remaining;
            let next_refresh = ((now / self.period) + 1) * self.period;
            ctx.wake_at(Tick(next_refresh));
            if let Some(&(next_done, _)) = self.pending.iter().min_by_key(|(at, _)| *at) {
                ctx.wake_at(Tick(next_done));
            }
            Ok(())
        }

        fn pending_work(&self) -> usize {
            self.pending.len()
        }
    }

    let refreshes = Rc::new(RefCell::new(Vec::new()));
    let mut source = ScriptSource {
        actions: vec![write(0, 1, 0, &[9])],
        ..ScriptSource::default()
    };
    let mut system = System::new(vec![0]).unwrap();
    system
        .mount(MemoryMount::device(
            PhysicalAddress(0),
            16,
            RefreshingTarget {
                period: 4,
                refreshes: refreshes.clone(),
                pending: Vec::new(),
            },
        ))
        .unwrap();
    system.add_source(0, 0, &mut source).unwrap();
    let run = system.run(LIMITS).unwrap();

    assert_eq!(run.stop, StopReason::Idle);
    assert!(run.drain_complete);
    assert_eq!(run.tick, 15);
    assert_eq!(*refreshes.borrow(), vec![4, 8, 12]);
}

#[test]
fn non_empty_source_pending_work_blocks_premature_drain_completion() {
    let pending_flag = Rc::new(Cell::new(true));

    struct AlwaysIdleSource(Rc<Cell<bool>>);
    impl Source for AlwaysIdleSource {
        fn has_pending_work(&self) -> bool {
            self.0.get()
        }
        fn on_event(&mut self, _at: u64, event: SourceEvent) -> Vec<SourceAction> {
            match event {
                SourceEvent::Wake => vec![SourceAction::Exit(0)],
                SourceEvent::Response(_) => Vec::new(),
            }
        }
    }

    let mut system = System::new(vec![0]).unwrap();
    system
        .add_source(0, 0, AlwaysIdleSource(pending_flag.clone()))
        .unwrap();
    let run = system.run(LIMITS).unwrap();

    assert_eq!(run.stop, StopReason::Exit(0));
    assert!(!run.drain_complete);
    assert!(run.outstanding > 0);
}

#[test]
fn same_tick_ordering_and_fair_retry_prevent_starvation_under_contention() {
    struct ContendedAsyncTarget {
        in_flight: Option<(u64, TargetRequestId, SourceId)>,
        retry_armed: bool,
        accepted_sources: Rc<RefCell<Vec<(u64, SourceId)>>>,
    }

    impl MemoryTarget for ContendedAsyncTarget {
        fn try_send(
            &mut self,
            id: TargetRequestId,
            _offset: usize,
            request: &Request,
            ctx: &mut TargetContext,
        ) -> Result<TargetSend, String> {
            if self.in_flight.is_some() {
                self.retry_armed = true;
                return Ok(TargetSend::Rejected);
            }
            self.accepted_sources
                .borrow_mut()
                .push((ctx.now().0, request.source));
            let done_at = ctx.now().0 + 5;
            self.in_flight = Some((done_at, id, request.source));
            ctx.wake_at(Tick(done_at));
            Ok(TargetSend::Accepted)
        }

        fn advance(&mut self, ctx: &mut TargetContext) -> Result<(), String> {
            if let Some((at, id, _)) = self.in_flight
                && at <= ctx.now().0
            {
                self.in_flight = None;
                ctx.complete(id, TargetCompletion::Respond(ResponseResult::WriteAck));
                if self.retry_armed {
                    self.retry_armed = false;
                    ctx.notify_retry();
                }
            }
            Ok(())
        }

        fn pending_work(&self) -> usize {
            usize::from(self.in_flight.is_some())
        }
    }

    let accepted = Rc::new(RefCell::new(Vec::new()));
    let mut a = ScriptSource {
        actions: vec![write(0, 0, 0, &[1]), write(0, 1, 0, &[2])],
        ..ScriptSource::default()
    };
    let mut b = ScriptSource {
        actions: vec![write(0, 0, 0, &[3]), write(0, 1, 0, &[4])],
        ..ScriptSource::default()
    };
    let mut system = System::new(vec![0, 1]).unwrap();
    system
        .mount(MemoryMount::device(
            PhysicalAddress(0),
            16,
            ContendedAsyncTarget {
                in_flight: None,
                retry_armed: false,
                accepted_sources: accepted.clone(),
            },
        ))
        .unwrap();
    system.add_source(0, 0, &mut a).unwrap();
    system.add_source(1, 0, &mut b).unwrap();
    let run = system.run(LIMITS).unwrap();

    assert_eq!(run.stop, StopReason::Idle);
    assert!(run.drain_complete);
    assert_eq!(*accepted.borrow(), vec![(0, 0), (5, 1), (10, 0), (15, 1)]);
    assert_eq!(a.received.len(), 2);
    assert_eq!(b.received.len(), 2);
}

#[test]
fn generic_source_and_blocking_cpu_contend_on_shared_async_ram_target() {
    struct SharedAsyncRam {
        bytes: Vec<u8>,
        in_flight: Option<(u64, TargetRequestId, usize, Request)>,
        retry_armed: bool,
        accepted_sources: Rc<RefCell<Vec<SourceId>>>,
    }

    impl MemoryTarget for SharedAsyncRam {
        fn try_send(
            &mut self,
            id: TargetRequestId,
            offset: usize,
            request: &Request,
            ctx: &mut TargetContext,
        ) -> Result<TargetSend, String> {
            if self.in_flight.is_some() {
                self.retry_armed = true;
                return Ok(TargetSend::Rejected);
            }
            self.accepted_sources.borrow_mut().push(request.source);
            let done_at = ctx.now().0 + 3;
            self.in_flight = Some((done_at, id, offset, request.clone()));
            ctx.wake_at(Tick(done_at));
            Ok(TargetSend::Accepted)
        }

        fn advance(&mut self, ctx: &mut TargetContext) -> Result<(), String> {
            if let Some((at, id, offset, request)) = self.in_flight.take() {
                if at <= ctx.now().0 {
                    let result = match &request.operation {
                        Operation::Fetch { size } | Operation::Read { size } => {
                            ResponseResult::ReadData(self.bytes[offset..offset + size].into())
                        }
                        Operation::Write { data } => {
                            self.bytes[offset..offset + data.len()].copy_from_slice(data);
                            ResponseResult::WriteAck
                        }
                        _ => ResponseResult::Fault(gem5rs::memory::Fault::InvalidMmioAccess),
                    };
                    ctx.complete(id, TargetCompletion::Respond(result));
                    if self.retry_armed {
                        self.retry_armed = false;
                        ctx.notify_retry();
                    }
                } else {
                    self.in_flight = Some((at, id, offset, request));
                }
            }
            Ok(())
        }

        fn pending_work(&self) -> usize {
            usize::from(self.in_flight.is_some())
        }

        fn initialize(&mut self, offset: usize, data: &[u8]) -> Result<(), String> {
            self.bytes[offset..offset + data.len()].copy_from_slice(data);
            Ok(())
        }
    }

    let accepted = Rc::new(RefCell::new(Vec::new()));
    let mut cpu = gem5rs::cpu::BlockingCore::new(
        0,
        256,
        gem5rs::clock::CpuClock::new(gem5rs::clock::Tick(1)).unwrap(),
    );
    let mut dma_like = ScriptSource {
        actions: vec![
            write(0, 0, 128, &0x1122_3344_u32.to_le_bytes()),
            read(3, 1, 128, 4),
        ],
        ..ScriptSource::default()
    };

    let mut system = System::new(vec![0, 1]).unwrap();
    system
        .mount(MemoryMount::device(
            PhysicalAddress(0),
            256,
            SharedAsyncRam {
                bytes: vec![0; 256],
                in_flight: None,
                retry_armed: false,
                accepted_sources: accepted.clone(),
            },
        ))
        .unwrap();
    system
        .mount(gem5rs::memory::Route {
            base: 512,
            target: gem5rs::memory::Target::ExitMmio {
                width: 8,
                latency: 2,
            },
        })
        .unwrap();

    let program = [0x02a0_0513_u32, 0x2000_0593, 0x00a5_b023];
    let bytes: Vec<u8> = program.into_iter().flat_map(u32::to_le_bytes).collect();
    system.load_ram(0, &bytes).unwrap();
    system.add_cpu_source(0, 0, &mut cpu).unwrap();
    system.add_source(1, 0, &mut dma_like).unwrap();

    let run = system.run(LIMITS).unwrap();
    assert_eq!(run.stop, StopReason::Exit(42));
    assert!(run.drain_complete);
    assert!(accepted.borrow().contains(&0));
    assert!(accepted.borrow().contains(&1));
    assert_eq!(
        dma_like.received,
        vec![
            (6, 0, ResponseResult::WriteAck),
            (
                12,
                1,
                ResponseResult::ReadData(0x1122_3344_u32.to_le_bytes().as_slice().into())
            ),
        ]
    );
}

#[test]
fn startup_wake_runs_periodic_maintenance_before_first_request_without_keeping_system_alive() {
    const PERIOD: u64 = 3;

    struct MaintainingTarget {
        maintenance: Rc<RefCell<Vec<u64>>>,
        first_send_maintenance: Rc<RefCell<Option<Vec<u64>>>>,
        pending: Option<(u64, TargetRequestId, u8)>,
    }

    impl MemoryTarget for MaintainingTarget {
        fn start(&mut self, ctx: &mut TargetContext) -> Result<(), String> {
            ctx.wake_at(Tick(PERIOD));
            Ok(())
        }

        fn try_send(
            &mut self,
            id: TargetRequestId,
            _offset: usize,
            _request: &Request,
            ctx: &mut TargetContext,
        ) -> Result<TargetSend, String> {
            let seen = self.maintenance.borrow().clone();
            self.first_send_maintenance.borrow_mut().get_or_insert(seen);
            let value = self.maintenance.borrow().len() as u8;
            let done_at = ctx.now().0 + 1;
            self.pending = Some((done_at, id, value));
            ctx.wake_at(Tick(done_at));
            Ok(TargetSend::Accepted)
        }

        fn advance(&mut self, ctx: &mut TargetContext) -> Result<(), String> {
            let now = ctx.now().0;
            if now > 0 && now.is_multiple_of(PERIOD) {
                self.maintenance.borrow_mut().push(now);
                ctx.wake_at(Tick(now + PERIOD));
            }
            if let Some((at, id, value)) = self.pending
                && at <= now
            {
                self.pending = None;
                ctx.complete(
                    id,
                    TargetCompletion::Respond(ResponseResult::ReadData(vec![value].into())),
                );
            }
            Ok(())
        }

        fn pending_work(&self) -> usize {
            usize::from(self.pending.is_some())
        }
    }

    let maintenance = Rc::new(RefCell::new(Vec::new()));
    let first_send_maintenance = Rc::new(RefCell::new(None));
    let mut source = ScriptSource {
        actions: vec![read(10, 1, 0, 1)],
        ..ScriptSource::default()
    };
    let mut system = System::new(vec![0]).unwrap();
    system
        .mount(MemoryMount::device(
            PhysicalAddress(0),
            16,
            MaintainingTarget {
                maintenance: maintenance.clone(),
                first_send_maintenance: first_send_maintenance.clone(),
                pending: None,
            },
        ))
        .unwrap();
    system.add_source(0, 0, &mut source).unwrap();
    let run = system.run(LIMITS).unwrap();

    assert_eq!(*maintenance.borrow(), vec![3, 6, 9]);
    assert_eq!(*first_send_maintenance.borrow(), Some(vec![3, 6, 9]));
    assert_eq!(
        source.received,
        vec![(11, 1, ResponseResult::ReadData(vec![3].into()))]
    );
    assert_eq!(run.stop, StopReason::Idle);
    assert!(run.drain_complete);
    assert_eq!(run.tick, 11);
}

#[test]
fn failed_startup_mount_is_transactionally_invisible_to_later_runs() {
    #[derive(Clone, Copy)]
    enum StartupFailure {
        StartError,
        CompletionWithoutRequest,
    }

    struct FailingStartupTarget {
        failure: StartupFailure,
    }

    impl MemoryTarget for FailingStartupTarget {
        fn start(&mut self, ctx: &mut TargetContext) -> Result<(), String> {
            ctx.wake_at(Tick(3));
            match self.failure {
                StartupFailure::StartError => Err("induced startup failure".into()),
                StartupFailure::CompletionWithoutRequest => {
                    ctx.complete(
                        TargetRequestId(0),
                        TargetCompletion::Respond(ResponseResult::WriteAck),
                    );
                    Ok(())
                }
            }
        }

        fn try_send(
            &mut self,
            _id: TargetRequestId,
            _offset: usize,
            _request: &Request,
            _ctx: &mut TargetContext,
        ) -> Result<TargetSend, String> {
            Err("failed startup target must never accept requests".into())
        }

        fn advance(&mut self, _ctx: &mut TargetContext) -> Result<(), String> {
            Ok(())
        }

        fn pending_work(&self) -> usize {
            0
        }
    }

    let assemble = |failure: Option<(StartupFailure, &str)>| {
        let mut source = ScriptSource {
            actions: vec![read(10, 1, 0, 1)],
            ..ScriptSource::default()
        };
        let mut system = System::new(vec![0]).unwrap();
        if let Some((failure, expected)) = failure {
            let err = system
                .mount(MemoryMount::device(
                    PhysicalAddress(0),
                    16,
                    FailingStartupTarget { failure },
                ))
                .unwrap_err();
            assert!(err.contains(expected), "unexpected startup error: {err}");
        }
        system
            .mount(gem5rs::memory::Route {
                base: 0,
                target: gem5rs::memory::Target::FixedRam {
                    bandwidth: None,
                    issue_interval: Tick(0),
                    size_bytes: 64,
                    latency: 10,
                    capacity: 4,
                },
            })
            .unwrap();
        system.add_source(0, 0, &mut source).unwrap();
        let run = system.run(LIMITS).unwrap();
        (run, source)
    };

    let (baseline, baseline_source) = assemble(None);
    assert_eq!(baseline.stop, StopReason::Idle);
    assert!(baseline.drain_complete);
    assert_eq!(baseline.transactions.len(), 1);
    assert_eq!(baseline.transactions[0].request.id, 1);
    assert_eq!(baseline.transactions[0].accepted_at, Some(10));
    assert_eq!(baseline.transactions[0].completed_at, Some(20));
    assert_eq!(baseline.transactions[0].delivered_at, Some(20));
    assert_eq!(
        baseline.transactions[0].result,
        Some(ResponseResult::ReadData(vec![0].into()))
    );
    assert_eq!(
        baseline_source.received,
        vec![(20, 1, ResponseResult::ReadData(vec![0].into()))]
    );

    let cases = [
        (StartupFailure::StartError, "induced startup failure"),
        (
            StartupFailure::CompletionWithoutRequest,
            "completed requests before startup registration",
        ),
    ];
    for (failure, expected) in cases {
        let (run, source) = assemble(Some((failure, expected)));
        assert_eq!(run.stop, StopReason::Idle);
        assert!(run.drain_complete);
        assert_eq!(run.events, baseline.events);
        assert_eq!(run.transactions, baseline.transactions);
        assert_eq!(source.received, baseline_source.received);
    }
}

#[test]
fn natural_drain_finishes_background_write_after_early_ack_without_second_response() {
    const MAINTENANCE_PERIOD: u64 = 3;
    const PHYSICAL_DELAY: u64 = 7;

    struct DrainingWriteTarget {
        begin_drains: Rc<RefCell<Vec<u64>>>,
        physical_done: Rc<Cell<Option<u64>>>,
        maintenance: Rc<RefCell<Vec<u64>>>,
        pending_writes: usize,
        drain_done_at: Option<u64>,
    }

    impl MemoryTarget for DrainingWriteTarget {
        fn start(&mut self, ctx: &mut TargetContext) -> Result<(), String> {
            ctx.wake_at(Tick(MAINTENANCE_PERIOD));
            Ok(())
        }

        fn try_send(
            &mut self,
            id: TargetRequestId,
            _offset: usize,
            request: &Request,
            ctx: &mut TargetContext,
        ) -> Result<TargetSend, String> {
            if !matches!(request.operation, Operation::Write { .. }) {
                return Ok(TargetSend::Fault(gem5rs::memory::Fault::InvalidMmioAccess));
            }
            self.pending_writes += 1;
            ctx.complete(id, TargetCompletion::Respond(ResponseResult::WriteAck));
            Ok(TargetSend::Accepted)
        }

        fn begin_drain(&mut self, ctx: &mut TargetContext) -> Result<(), String> {
            assert!(
                self.drain_done_at.is_none(),
                "begin_drain must be called once"
            );
            let now = ctx.now().0;
            self.begin_drains.borrow_mut().push(now);
            self.drain_done_at = Some(now + PHYSICAL_DELAY);
            ctx.wake_at(Tick(now + PHYSICAL_DELAY));
            Ok(())
        }

        fn advance(&mut self, ctx: &mut TargetContext) -> Result<(), String> {
            let now = ctx.now().0;
            if now > 0 && now.is_multiple_of(MAINTENANCE_PERIOD) {
                self.maintenance.borrow_mut().push(now);
                ctx.wake_at(Tick(now + MAINTENANCE_PERIOD));
            }
            if let Some(done_at) = self.drain_done_at
                && done_at <= now
            {
                self.drain_done_at = None;
                self.pending_writes = 0;
                self.physical_done.set(Some(now));
            }
            Ok(())
        }

        fn pending_work(&self) -> usize {
            self.pending_writes
        }
    }

    struct Expect {
        writes: Vec<SourceAction>,
        responses: Vec<(u64, u64, ResponseResult)>,
        begin_drains: Vec<u64>,
        physical_done: u64,
        maintenance: Vec<u64>,
    }

    let cases = [
        Expect {
            writes: vec![write(0, 1, 0, &[7])],
            responses: vec![(1, 1, ResponseResult::WriteAck)],
            begin_drains: vec![2],
            physical_done: 9,
            maintenance: vec![3, 6, 9],
        },
        Expect {
            writes: vec![write(0, 1, 0, &[7]), write(20, 2, 8, &[8])],
            responses: vec![
                (1, 1, ResponseResult::WriteAck),
                (21, 2, ResponseResult::WriteAck),
            ],
            begin_drains: vec![22],
            physical_done: 29,
            maintenance: vec![3, 6, 9, 12, 15, 18, 21, 24, 27],
        },
    ];

    for Expect {
        writes,
        responses,
        begin_drains: expected_begin_drains,
        physical_done: expected_physical_done,
        maintenance: expected_maintenance,
    } in cases
    {
        let begin_drains = Rc::new(RefCell::new(Vec::new()));
        let physical_done = Rc::new(Cell::new(None));
        let maintenance = Rc::new(RefCell::new(Vec::new()));
        let mut source = ScriptSource {
            actions: writes,
            ..ScriptSource::default()
        };
        let mut system = System::new(vec![0]).unwrap();
        system
            .mount(MemoryMount::device(
                PhysicalAddress(0),
                16,
                DrainingWriteTarget {
                    begin_drains: begin_drains.clone(),
                    physical_done: physical_done.clone(),
                    maintenance: maintenance.clone(),
                    pending_writes: 0,
                    drain_done_at: None,
                },
            ))
            .unwrap();
        system.add_source(0, 0, &mut source).unwrap();
        let run = system.run(LIMITS).unwrap();

        let last_accept = run
            .transactions
            .iter()
            .filter_map(|transaction| transaction.accepted_at)
            .max()
            .unwrap();
        assert!(
            begin_drains.borrow().iter().all(|&at| at > last_accept),
            "drain must begin after the last accept"
        );
        assert_eq!(*begin_drains.borrow(), expected_begin_drains);
        assert_eq!(source.received, responses);
        assert_eq!(physical_done.get(), Some(expected_physical_done));
        assert_eq!(*maintenance.borrow(), expected_maintenance);
        assert_eq!(run.stop, StopReason::Idle);
        assert!(run.drain_complete);
        assert_eq!(run.tick, expected_physical_done);
        assert_eq!(run.transactions.len(), responses.len());
    }
}

#[test]
fn explicit_source_stop_waits_for_begin_drain_physical_completion() {
    const PHYSICAL_DELAY: u64 = 7;

    struct TerminalDrainTarget {
        begin_drains: Rc<RefCell<Vec<u64>>>,
        physical_done: Rc<Cell<Option<u64>>>,
        accepted_id: Option<TargetRequestId>,
        drain_done_at: Option<u64>,
        physical_pending: bool,
    }

    impl MemoryTarget for TerminalDrainTarget {
        fn try_send(
            &mut self,
            id: TargetRequestId,
            _offset: usize,
            _request: &Request,
            _ctx: &mut TargetContext,
        ) -> Result<TargetSend, String> {
            assert!(self.accepted_id.is_none(), "only one write is expected");
            self.accepted_id = Some(id);
            Ok(TargetSend::Accepted)
        }

        fn begin_drain(&mut self, ctx: &mut TargetContext) -> Result<(), String> {
            let now = ctx.now().0;
            self.begin_drains.borrow_mut().push(now);
            let id = self
                .accepted_id
                .take()
                .expect("accepted write must survive until drain begins");
            self.physical_pending = true;
            self.drain_done_at = Some(now + PHYSICAL_DELAY);
            ctx.complete(id, TargetCompletion::Respond(ResponseResult::WriteAck));
            ctx.wake_at(Tick(now + PHYSICAL_DELAY));
            Ok(())
        }

        fn advance(&mut self, ctx: &mut TargetContext) -> Result<(), String> {
            let now = ctx.now().0;
            if let Some(done_at) = self.drain_done_at
                && done_at <= now
            {
                self.drain_done_at = None;
                self.physical_pending = false;
                self.physical_done.set(Some(now));
            }
            Ok(())
        }

        fn pending_work(&self) -> usize {
            usize::from(self.accepted_id.is_some()) + usize::from(self.physical_pending)
        }
    }

    struct StopSource {
        reason: &'static str,
    }

    impl Source for StopSource {
        fn on_event(&mut self, _at: u64, event: SourceEvent) -> Vec<SourceAction> {
            match event {
                SourceEvent::Wake => vec![SourceAction::Stop(self.reason.to_string())],
                SourceEvent::Response(_) => Vec::new(),
            }
        }
    }

    let begin_drains = Rc::new(RefCell::new(Vec::new()));
    let physical_done = Rc::new(Cell::new(None));
    let mut writer = ScriptSource {
        actions: vec![write(0, 1, 0, &[0x5a])],
        ..ScriptSource::default()
    };
    let mut stopper = StopSource {
        reason: "terminal stop",
    };
    let mut system = System::new(vec![0, 1]).unwrap();
    system
        .mount(MemoryMount::device(
            PhysicalAddress(0),
            16,
            TerminalDrainTarget {
                begin_drains: begin_drains.clone(),
                physical_done: physical_done.clone(),
                accepted_id: None,
                drain_done_at: None,
                physical_pending: false,
            },
        ))
        .unwrap();
    system.add_source(0, 0, &mut writer).unwrap();
    system.add_source(1, 2, &mut stopper).unwrap();
    let run = system.run(LIMITS).unwrap();

    assert_eq!(
        run.stop,
        StopReason::SourceStopped {
            source: 1,
            reason: "terminal stop".into()
        }
    );
    assert_eq!(*begin_drains.borrow(), vec![3]);
    assert_eq!(writer.received, vec![(3, 1, ResponseResult::WriteAck)]);
    assert_eq!(physical_done.get(), Some(10));
    assert_eq!(run.tick, 10);
    assert!(run.drain_complete);
    assert_eq!(run.transactions.len(), 1);
    assert_eq!(run.transactions[0].accepted_at, Some(0));
    assert_eq!(run.transactions[0].withdrawn_at, None);
}

#[test]
fn begin_drain_immediate_wake_runs_same_tick_without_second_response() {
    const PHYSICAL_DELAY: u64 = 7;

    struct ImmediatePollTarget {
        begin_drains: Rc<RefCell<Vec<u64>>>,
        immediate_polls: Rc<RefCell<Vec<u64>>>,
        physical_done: Rc<Cell<Option<u64>>>,
        pending_writes: usize,
        drain_started_at: Option<u64>,
        drained: bool,
    }

    impl MemoryTarget for ImmediatePollTarget {
        fn try_send(
            &mut self,
            id: TargetRequestId,
            _offset: usize,
            request: &Request,
            ctx: &mut TargetContext,
        ) -> Result<TargetSend, String> {
            assert!(matches!(request.operation, Operation::Write { .. }));
            self.pending_writes += 1;
            ctx.complete(id, TargetCompletion::Respond(ResponseResult::WriteAck));
            Ok(TargetSend::Accepted)
        }

        fn begin_drain(&mut self, ctx: &mut TargetContext) -> Result<(), String> {
            assert!(
                self.drain_started_at.is_none(),
                "begin_drain must be called once"
            );
            let now = ctx.now().0;
            self.begin_drains.borrow_mut().push(now);
            self.drain_started_at = Some(now);
            ctx.wake_at(ctx.now());
            Ok(())
        }

        fn advance(&mut self, ctx: &mut TargetContext) -> Result<(), String> {
            let now = ctx.now().0;
            if let Some(start) = self.drain_started_at {
                if !self.drained {
                    assert_eq!(
                        now, start,
                        "immediate poll must run in the notification tick"
                    );
                    self.drained = true;
                    self.immediate_polls.borrow_mut().push(now);
                    ctx.wake_at(Tick(now + PHYSICAL_DELAY));
                } else if now >= start + PHYSICAL_DELAY {
                    self.drain_started_at = None;
                    self.pending_writes = 0;
                    self.physical_done.set(Some(now));
                }
            }
            Ok(())
        }

        fn pending_work(&self) -> usize {
            self.pending_writes
        }
    }

    let begin_drains = Rc::new(RefCell::new(Vec::new()));
    let immediate_polls = Rc::new(RefCell::new(Vec::new()));
    let physical_done = Rc::new(Cell::new(None));
    let mut writer = ScriptSource {
        actions: vec![write(0, 1, 0, &[0x33])],
        ..ScriptSource::default()
    };
    let mut system = System::new(vec![0]).unwrap();
    system
        .mount(MemoryMount::device(
            PhysicalAddress(0),
            16,
            ImmediatePollTarget {
                begin_drains: begin_drains.clone(),
                immediate_polls: immediate_polls.clone(),
                physical_done: physical_done.clone(),
                pending_writes: 0,
                drain_started_at: None,
                drained: false,
            },
        ))
        .unwrap();
    system.add_source(0, 0, &mut writer).unwrap();
    let run = system.run(LIMITS).unwrap();

    assert_eq!(*begin_drains.borrow(), vec![2]);
    assert_eq!(*immediate_polls.borrow(), vec![2]);
    assert_eq!(writer.received, vec![(1, 1, ResponseResult::WriteAck)]);
    assert_eq!(physical_done.get(), Some(9));
    assert_eq!(run.stop, StopReason::Idle);
    assert_eq!(run.tick, 9);
    assert!(run.drain_complete);
    assert_eq!(run.transactions.len(), 1);
}

#[test]
fn staggered_arrivals_during_fixed_target_pacing_do_not_incur_spurious_rejections() {
    let mut staggered = ScriptSource {
        actions: vec![read(0, 0, 0, 8), read(2, 1, 8, 8)],
        ..ScriptSource::default()
    };
    let mut system = System::new(vec![0]).unwrap();
    system
        .mount(gem5rs::memory::Route {
            base: 0,
            target: gem5rs::memory::Target::FixedRam {
                bandwidth: None,
                issue_interval: Tick(5),
                size_bytes: 64,
                latency: 10,
                capacity: 4,
            },
        })
        .unwrap();
    system.add_source(0, 0, &mut staggered).unwrap();
    let run = system.run(LIMITS).unwrap();

    assert_eq!(run.stop, StopReason::Idle);
    assert!(run.drain_complete);
    assert_eq!(run.stats.rejected, 0);
    assert_eq!(run.stats.retries, 0);
    assert_eq!(run.transactions[0].accepted_at, Some(0));
    assert_eq!(run.transactions[0].completed_at, Some(10));
    assert_eq!(run.transactions[1].attempts, vec![5]);
    assert!(run.transactions[1].retries.is_empty());
    assert_eq!(run.transactions[1].accepted_at, Some(5));
    assert_eq!(run.transactions[1].completed_at, Some(15));
}

#[cfg(feature = "ramulator")]
#[path = "async_target_protocol/ramulator.rs"]
mod ramulator;

#[path = "async_target_protocol/completion.rs"]
mod completion;

#[test]
fn same_tick_arbitration_continuation_sees_every_admission_before_deferred_completion() {
    #[derive(Clone, Copy)]
    enum Continuation {
        Immediate,
        Deferred { wake: u64 },
        SecondAdmission,
    }

    type AdmissionSnapshot = (u64, Vec<TargetRequestId>);

    struct SameTickTarget {
        mode: Continuation,
        polls: u64,
        accepted: Rc<RefCell<Vec<TargetRequestId>>>,
        advance_snapshots: Rc<RefCell<Vec<AdmissionSnapshot>>>,
    }

    impl MemoryTarget for SameTickTarget {
        fn try_send(
            &mut self,
            id: TargetRequestId,
            _offset: usize,
            _request: &Request,
            ctx: &mut TargetContext,
        ) -> Result<TargetSend, String> {
            self.accepted.borrow_mut().push(id);
            ctx.wake_at(ctx.now());
            Ok(TargetSend::Accepted)
        }

        fn advance(&mut self, ctx: &mut TargetContext) -> Result<(), String> {
            let accepted = self.accepted.borrow().clone();
            self.advance_snapshots
                .borrow_mut()
                .push((ctx.now().0, accepted.clone()));
            let poll = self.polls;
            self.polls += 1;
            let done = match self.mode {
                Continuation::Immediate => true,
                Continuation::Deferred { wake } => ctx.now().0 >= wake,
                Continuation::SecondAdmission => poll > 0,
            };
            if !done {
                match self.mode {
                    Continuation::Immediate => {}
                    Continuation::Deferred { wake } => ctx.wake_at(Tick(wake)),
                    Continuation::SecondAdmission => ctx.wake_at(ctx.now()),
                }
                return Ok(());
            }
            self.accepted.borrow_mut().clear();
            for id in accepted {
                ctx.complete(id, TargetCompletion::Respond(ResponseResult::WriteAck));
            }
            Ok(())
        }

        fn pending_work(&self) -> usize {
            self.accepted.borrow().len()
        }
    }

    struct Expect {
        mode: Continuation,
        polls: Vec<u64>,
        completed_at: u64,
        delivered_at: u64,
        stop_tick: u64,
    }

    let cases = [
        Expect {
            mode: Continuation::Immediate,
            polls: vec![0],
            completed_at: 1,
            delivered_at: 1,
            stop_tick: 1,
        },
        Expect {
            mode: Continuation::Deferred { wake: 5 },
            polls: vec![0, 5],
            completed_at: 5,
            delivered_at: 5,
            stop_tick: 5,
        },
        Expect {
            mode: Continuation::SecondAdmission,
            polls: vec![0, 0],
            completed_at: 1,
            delivered_at: 1,
            stop_tick: 1,
        },
    ];

    let mut events = Vec::new();
    for Expect {
        mode,
        polls,
        completed_at,
        delivered_at,
        stop_tick,
    } in cases
    {
        let accepted = Rc::new(RefCell::new(Vec::new()));
        let advance_snapshots = Rc::new(RefCell::new(Vec::new()));
        let mut a = ScriptSource {
            actions: vec![write(0, 1, 0, &[0x11])],
            ..ScriptSource::default()
        };
        let mut b = ScriptSource {
            actions: vec![write(0, 1, 8, &[0x22])],
            ..ScriptSource::default()
        };
        let mut system = System::new(vec![0, 1]).unwrap();
        system
            .mount(MemoryMount::device(
                PhysicalAddress(0),
                16,
                SameTickTarget {
                    mode,
                    polls: 0,
                    accepted: accepted.clone(),
                    advance_snapshots: advance_snapshots.clone(),
                },
            ))
            .unwrap();
        system.add_source(0, 0, &mut a).unwrap();
        system.add_source(1, 0, &mut b).unwrap();
        let run = system.run(LIMITS).unwrap();
        events.push(run.events);

        let both = vec![TargetRequestId(0), TargetRequestId(1)];
        assert_eq!(
            *advance_snapshots.borrow(),
            polls
                .into_iter()
                .map(|at| (at, both.clone()))
                .collect::<Vec<_>>()
        );
        assert_eq!(
            a.received,
            vec![(delivered_at, 1, ResponseResult::WriteAck)]
        );
        assert_eq!(
            b.received,
            vec![(delivered_at, 1, ResponseResult::WriteAck)]
        );
        assert_eq!(run.stop, StopReason::Idle);
        assert!(run.drain_complete);
        assert_eq!(run.tick, stop_tick);
        assert_eq!(run.transactions.len(), 2);
        for transaction in &run.transactions {
            assert_eq!(transaction.accepted_at, Some(0));
            assert_eq!(transaction.completed_at, Some(completed_at));
            assert_eq!(transaction.delivered_at, Some(delivered_at));
            assert_eq!(transaction.result, Some(ResponseResult::WriteAck));
        }
    }
    assert_eq!(events[2], events[0] + 1);
}

#[test]
fn finish_input_drains_retried_write_through_real_target_event_queue() {
    const BURST_BYTES: usize = 4;
    const SLOTS: usize = 2;
    const LOW_WATER: usize = 1;
    const PHYSICAL_DELAY: u64 = 7;

    #[derive(Clone, Copy)]
    struct Attempt {
        at: u64,
        target: TargetRequestId,
        request: u64,
        bursts: usize,
    }

    struct BurstDrainTarget {
        queued_bursts: usize,
        in_flight_bursts: usize,
        draining: bool,
        data_end_at: Option<u64>,
        begin_drains: Rc<RefCell<Vec<u64>>>,
        physical_completions: Rc<RefCell<Vec<(u64, usize)>>>,
        source_pending: Rc<Cell<bool>>,
        pending_at_drain: Rc<Cell<Option<bool>>>,
        attempts: Rc<RefCell<Vec<Attempt>>>,
        accepted: Rc<RefCell<Vec<Attempt>>>,
    }

    impl MemoryTarget for BurstDrainTarget {
        fn try_send(
            &mut self,
            id: TargetRequestId,
            _offset: usize,
            request: &Request,
            ctx: &mut TargetContext,
        ) -> Result<TargetSend, String> {
            let Operation::Write { data } = &request.operation else {
                return Ok(TargetSend::Fault(gem5rs::memory::Fault::InvalidMmioAccess));
            };
            let attempt = Attempt {
                at: ctx.now().0,
                target: id,
                request: request.id,
                bursts: data.len().div_ceil(BURST_BYTES),
            };
            self.attempts.borrow_mut().push(attempt);
            if self.queued_bursts + attempt.bursts > SLOTS {
                return Ok(TargetSend::Rejected);
            }
            self.queued_bursts += attempt.bursts;
            self.accepted.borrow_mut().push(attempt);
            ctx.complete(id, TargetCompletion::Respond(ResponseResult::WriteAck));
            Ok(TargetSend::Accepted)
        }

        fn begin_drain(&mut self, ctx: &mut TargetContext) -> Result<(), String> {
            assert!(!self.draining, "begin_drain must be called once");
            self.begin_drains.borrow_mut().push(ctx.now().0);
            self.pending_at_drain.set(Some(self.source_pending.get()));
            self.draining = true;
            ctx.wake_at(ctx.now());
            Ok(())
        }

        fn advance(&mut self, ctx: &mut TargetContext) -> Result<(), String> {
            let now = ctx.now().0;
            if let Some(end) = self.data_end_at {
                if end > now {
                    return Ok(());
                }
                self.data_end_at = None;
                if self.in_flight_bursts > 0 {
                    self.physical_completions
                        .borrow_mut()
                        .push((now, self.in_flight_bursts));
                    self.in_flight_bursts = 0;
                }
            }
            if self.draining || self.queued_bursts > LOW_WATER {
                self.in_flight_bursts = self.queued_bursts;
                self.queued_bursts = 0;
                if self.in_flight_bursts > 0 {
                    self.data_end_at = Some(now + PHYSICAL_DELAY);
                    ctx.wake_at(Tick(now + PHYSICAL_DELAY));
                }
                if self.draining {
                    ctx.notify_retry();
                }
            }
            Ok(())
        }

        fn pending_work(&self) -> usize {
            self.queued_bursts + self.in_flight_bursts
        }
    }

    let begin_drains = Rc::new(RefCell::new(Vec::new()));
    let physical_completions = Rc::new(RefCell::new(Vec::new()));
    let source_pending = Rc::new(Cell::new(true));
    let pending_at_drain = Rc::new(Cell::new(None));
    let attempts = Rc::new(RefCell::new(Vec::new()));
    let accepted = Rc::new(RefCell::new(Vec::new()));
    let mut source = ScriptSource {
        actions: vec![
            write(0, 1, 0, &[1, 2, 3, 4]),
            write(0, 2, 4, &[5, 6, 7, 8, 9, 10, 11, 12]),
            SourceAction::FinishInput,
        ],
        pending_work: source_pending.clone(),
        pending_until_response: Some(2),
        ..ScriptSource::default()
    };
    let mut system = System::new(vec![0]).unwrap();
    system
        .mount(MemoryMount::device(
            PhysicalAddress(0),
            64,
            BurstDrainTarget {
                queued_bursts: 0,
                in_flight_bursts: 0,
                draining: false,
                data_end_at: None,
                begin_drains: begin_drains.clone(),
                physical_completions: physical_completions.clone(),
                source_pending,
                pending_at_drain: pending_at_drain.clone(),
                attempts: attempts.clone(),
                accepted: accepted.clone(),
            },
        ))
        .unwrap();
    system.add_source(0, 0, &mut source).unwrap();
    let run = system.run(LIMITS).unwrap();

    assert_eq!(run.stop, StopReason::Idle);
    assert!(run.drain_complete);
    assert_eq!(run.tick, 15);
    assert_eq!(*begin_drains.borrow(), vec![1]);
    assert_eq!(pending_at_drain.get(), Some(true));
    assert_eq!(*physical_completions.borrow(), vec![(8, 1), (15, 2)]);
    assert_eq!(
        physical_completions
            .borrow()
            .iter()
            .map(|(_, bursts)| bursts)
            .sum::<usize>(),
        3
    );

    let attempts = attempts.borrow();
    assert_eq!(attempts.len(), 3);
    assert_eq!(
        attempts
            .iter()
            .map(|a| (a.at, a.request))
            .collect::<Vec<_>>(),
        vec![(0, 1), (0, 2), (1, 2)]
    );
    assert_eq!(attempts[2].target, attempts[1].target);
    assert_eq!(attempts[1].bursts, 2);
    assert_eq!(attempts[2].bursts, 2);

    let accepted = accepted.borrow();
    assert_eq!(accepted.len(), 2);
    assert_eq!(
        accepted
            .iter()
            .map(|a| (a.at, a.request))
            .collect::<Vec<_>>(),
        vec![(0, 1), (1, 2)]
    );
    assert_eq!(accepted[1].target, attempts[1].target);

    assert_eq!(
        source.received,
        vec![
            (1, 1, ResponseResult::WriteAck),
            (2, 2, ResponseResult::WriteAck),
        ]
    );
    assert_eq!(run.stats.rejected, 1);
    assert_eq!(run.stats.retries, 1);
    assert_eq!(run.transactions.len(), 2);
    assert_eq!(run.transactions[0].request.id, 1);
    assert_eq!(run.transactions[0].accepted_at, Some(0));
    assert_eq!(run.transactions[0].completed_at, Some(1));
    assert_eq!(run.transactions[0].delivered_at, Some(1));
    assert_eq!(run.transactions[0].withdrawn_at, None);
    assert_eq!(run.transactions[1].request.id, 2);
    assert_eq!(run.transactions[1].attempts, vec![0, 1]);
    assert_eq!(run.transactions[1].retries, vec![1]);
    assert_eq!(run.transactions[1].accepted_at, Some(1));
    assert_eq!(run.transactions[1].completed_at, Some(2));
    assert_eq!(run.transactions[1].delivered_at, Some(2));
    assert_eq!(run.transactions[1].withdrawn_at, None);
}

#[test]
fn finish_input_waits_for_pending_private_component_wakes() {
    struct FinishOnly;

    impl Source for FinishOnly {
        fn on_event(&mut self, _at: u64, event: SourceEvent) -> Vec<SourceAction> {
            match event {
                SourceEvent::Wake => vec![SourceAction::FinishInput],
                SourceEvent::Response(_) => Vec::new(),
            }
        }
    }

    struct TwoStep {
        wakes: Rc<RefCell<Vec<u64>>>,
        remaining: usize,
    }

    impl PrivateComponent for TwoStep {
        fn on_wake(&mut self, at: Tick) -> Result<Option<std::num::NonZeroU64>, String> {
            self.wakes.borrow_mut().push(at.0);
            self.remaining -= 1;
            Ok((self.remaining > 0).then(|| std::num::NonZeroU64::new(3).unwrap()))
        }
    }

    let wakes = Rc::new(RefCell::new(Vec::new()));
    let mut system = System::new(vec![0]).unwrap();
    system
        .add_component(
            "two-step",
            Tick(5),
            TwoStep {
                wakes: wakes.clone(),
                remaining: 2,
            },
        )
        .unwrap();
    system.add_source(0, 0, FinishOnly).unwrap();
    let run = system.run(LIMITS).unwrap();

    assert_eq!(*wakes.borrow(), vec![5, 8]);
    assert_eq!(run.stop, StopReason::Idle);
    assert!(run.drain_complete);
    assert_eq!(run.tick, 8);
}

#[test]
fn finish_input_preserves_future_send_until_its_arrival() {
    let accepted = Rc::new(RefCell::new(Vec::new()));
    let begin_drains = Rc::new(RefCell::new(Vec::new()));
    let mut source = ScriptSource {
        actions: vec![write(5, 1, 0, &[7]), SourceAction::FinishInput],
        ..ScriptSource::default()
    };
    let mut system = System::new(vec![0]).unwrap();
    system
        .mount(MemoryMount::device(
            PhysicalAddress(0),
            64,
            DelayedTarget {
                accepted: accepted.clone(),
                begin_drains: begin_drains.clone(),
                pending: Vec::new(),
            },
        ))
        .unwrap();
    system.add_source(0, 0, &mut source).unwrap();
    let run = system.run(LIMITS).unwrap();

    assert_eq!(run.stop, StopReason::Idle);
    assert!(run.drain_complete);
    assert_eq!(*accepted.borrow(), vec![(5, 0)]);
    assert_eq!(*begin_drains.borrow(), vec![6]);
    assert_eq!(run.transactions.len(), 1);
    assert_eq!(run.transactions[0].arrived_at, 5);
    assert_eq!(run.transactions[0].accepted_at, Some(5));
    assert_eq!(run.transactions[0].completed_at, Some(15));
    assert_eq!(source.received, vec![(15, 1, ResponseResult::WriteAck)]);
    assert_eq!(run.tick, 15);
}

#[test]
fn finish_input_preserves_future_wake_at_until_it_executes() {
    let mut source = ScriptSource {
        actions: vec![SourceAction::WakeAt(5), SourceAction::FinishInput],
        ..ScriptSource::default()
    };
    let mut system = System::new(vec![0]).unwrap();
    system.add_source(0, 0, &mut source).unwrap();
    let run = system.run(LIMITS).unwrap();

    assert_eq!(run.stop, StopReason::Idle);
    assert!(run.drain_complete);
    assert_eq!(run.tick, 5);
    assert_eq!(run.events, 2);
}

#[test]
fn finished_source_may_not_emit_send_or_synchronize_in_response() {
    #[derive(Clone, Copy)]
    enum Emit {
        Send,
        Synchronize,
    }

    struct EmitsAfterFinish(Emit);

    impl Source for EmitsAfterFinish {
        fn on_event(&mut self, _at: u64, event: SourceEvent) -> Vec<SourceAction> {
            match event {
                SourceEvent::Wake => vec![write(0, 1, 0, &[7]), SourceAction::FinishInput],
                SourceEvent::Response(_) => vec![match self.0 {
                    Emit::Send => write(0, 2, 0, &[9]),
                    Emit::Synchronize => SourceAction::SynchronizeInstructions { id: 3 },
                }],
            }
        }
    }

    for emit in [Emit::Send, Emit::Synchronize] {
        let mut system = System::new(vec![0]).unwrap();
        system
            .mount(gem5rs::memory::Route {
                base: 0,
                target: gem5rs::memory::Target::FixedRam {
                    bandwidth: None,
                    issue_interval: Tick(0),
                    size_bytes: 64,
                    latency: 10,
                    capacity: 4,
                },
            })
            .unwrap();
        system.add_source(0, 0, EmitsAfterFinish(emit)).unwrap();
        let err = system.run(LIMITS).unwrap_err();
        assert!(err.contains("FinishInput"), "unexpected error: {err}");
    }
}

#[test]
fn finish_input_waits_for_every_owner_and_accepts_duplicate_finishes() {
    struct Staged {
        script: VecDeque<Vec<SourceAction>>,
        received: Rc<RefCell<Vec<(u64, u64, ResponseResult)>>>,
        output: usize,
        window: usize,
    }

    impl Source for Staged {
        fn request_window(&self) -> std::num::NonZeroUsize {
            std::num::NonZeroUsize::new(self.window).unwrap()
        }

        fn output(&self, _operation: &Operation) -> usize {
            self.output
        }

        fn on_event(&mut self, at: u64, event: SourceEvent) -> Vec<SourceAction> {
            match event {
                SourceEvent::Wake => self.script.pop_front().unwrap_or_default(),
                SourceEvent::Response(response) => {
                    self.received
                        .borrow_mut()
                        .push((at, response.id, response.result));
                    vec![SourceAction::FinishInput]
                }
            }
        }
    }

    let accepted = Rc::new(RefCell::new(Vec::new()));
    let begin_drains = Rc::new(RefCell::new(Vec::new()));
    let a_received = Rc::new(RefCell::new(Vec::new()));
    let b_received = Rc::new(RefCell::new(Vec::new()));
    let mut a = Staged {
        script: VecDeque::from([
            vec![SourceAction::FinishInput, SourceAction::WakeAt(2)],
            vec![SourceAction::FinishInput],
        ]),
        received: a_received.clone(),
        output: 0,
        window: 2,
    };
    let mut b = Staged {
        script: VecDeque::from([vec![write(0, 11, 0, &[9])]]),
        received: b_received.clone(),
        output: 1,
        window: 2,
    };

    let mut system = System::new(vec![0, 1, 2]).unwrap();
    system
        .mount(MemoryMount::device(
            PhysicalAddress(0),
            64,
            DelayedTarget {
                accepted: accepted.clone(),
                begin_drains: begin_drains.clone(),
                pending: Vec::new(),
            },
        ))
        .unwrap();
    system.add_source(0, 0, &mut a).unwrap();
    system.add_source(1, 0, &mut b).unwrap();
    system.bind_output(1, 1, 2).unwrap();
    let run = system.run(LIMITS).unwrap();

    assert_eq!(run.stop, StopReason::Idle);
    assert!(run.drain_complete);
    assert_eq!(*accepted.borrow(), vec![(0, 2)]);
    assert!(begin_drains.borrow().is_empty());
    assert!(a_received.borrow().is_empty());
    assert_eq!(
        *b_received.borrow(),
        vec![(10, 11, ResponseResult::WriteAck)]
    );
    assert_eq!(run.transactions.len(), 1);
    assert_eq!(run.transactions[0].accepted_at, Some(0));
    assert_eq!(run.transactions[0].delivered_at, Some(10));
    assert_eq!(run.tick, 10);
}

#[test]
fn retry_notifications_coalesce_and_do_not_survive_the_attempt() {
    struct Busy {
        first: bool,
    }

    impl MemoryTarget for Busy {
        fn try_send(
            &mut self,
            _: TargetRequestId,
            _: usize,
            _: &Request,
            ctx: &mut TargetContext,
        ) -> Result<TargetSend, String> {
            if std::mem::take(&mut self.first) {
                ctx.notify_retry();
                ctx.notify_retry();
            }
            Ok(TargetSend::Rejected)
        }

        fn advance(&mut self, _: &mut TargetContext) -> Result<(), String> {
            Ok(())
        }

        fn pending_work(&self) -> usize {
            0
        }
    }

    let mut source = ScriptSource {
        actions: vec![write(0, 0, 0, &[1]), write(5, 1, 0, &[2])],
        ..ScriptSource::default()
    };
    let mut system = System::new(vec![0]).unwrap();
    system
        .mount(MemoryMount::device(
            PhysicalAddress(0),
            8,
            Busy { first: true },
        ))
        .unwrap();
    system.add_source(0, 0, &mut source).unwrap();
    let run = system.run(LIMITS).unwrap();
    assert_eq!(run.transactions[0].attempts, [0, 0]);
    assert_eq!(run.transactions[0].retries, [0]);
    assert!(run.transactions[1].attempts.is_empty());
    assert_eq!(run.outstanding, 2);
    assert!(!run.drain_complete);
    assert!(source.received.is_empty());
}

#[test]
fn retry_borrows_the_original_write_payload_until_acceptance() {
    struct RetryWrite {
        payload: *const u8,
        ready: bool,
    }

    impl MemoryTarget for RetryWrite {
        fn try_packet(
            &mut self,
            packet: gem5rs::memory::Packet<'_>,
            ctx: &mut TargetContext,
        ) -> Result<TargetSend, String> {
            assert_eq!(packet.retry, self.ready);
            assert_eq!(packet.depth, 0);
            assert_eq!(packet.request.id, 1);
            assert_eq!(packet.offset, 0);
            self.try_send(packet.id, packet.offset, packet.request, ctx)
        }

        fn try_send(
            &mut self,
            id: TargetRequestId,
            _offset: usize,
            request: &Request,
            ctx: &mut TargetContext,
        ) -> Result<TargetSend, String> {
            let Operation::Write { data } = &request.operation else {
                panic!("expected write");
            };
            assert!(data.as_ptr() == self.payload);
            if !self.ready {
                ctx.wake_at(Tick(3));
                return Ok(TargetSend::Rejected);
            }
            ctx.complete(id, TargetCompletion::Respond(ResponseResult::WriteAck));
            Ok(TargetSend::Accepted)
        }

        fn advance(&mut self, ctx: &mut TargetContext) -> Result<(), String> {
            self.ready = true;
            ctx.notify_retry();
            Ok(())
        }

        fn pending_work(&self) -> usize {
            0
        }
    }

    let data = vec![42; 64];
    let target = RetryWrite {
        payload: data.as_ptr(),
        ready: false,
    };
    let mut source = ScriptSource {
        actions: vec![SourceAction::Send {
            at: 0,
            id: 1,
            address: PhysicalAddress(0),
            operation: Operation::Write { data },
        }],
        ..ScriptSource::default()
    };
    let mut system = System::new(vec![0]).unwrap();
    system
        .mount(MemoryMount::device(PhysicalAddress(0), 64, target))
        .unwrap();
    system.add_source(0, 0, &mut source).unwrap();
    let run = system.run(LIMITS).unwrap();
    assert!(run.drain_complete);
    assert_eq!(source.received, [(4, 1, ResponseResult::WriteAck)]);
}

#[test]
fn pending_input_wakes_do_not_poll_all_sources_for_drain() {
    struct PeriodicSource(Rc<Cell<u64>>);

    impl Source for PeriodicSource {
        fn has_pending_work(&self) -> bool {
            self.0.set(self.0.get() + 1);
            false
        }

        fn on_event(&mut self, at: u64, _: SourceEvent) -> Vec<SourceAction> {
            if at < 200 {
                vec![SourceAction::WakeAt(at + 1)]
            } else {
                vec![SourceAction::FinishInput]
            }
        }
    }

    let polls = Rc::new(Cell::new(0));
    let mut system = System::new(vec![0]).unwrap();
    system
        .add_source(0, 0, PeriodicSource(polls.clone()))
        .unwrap();
    let run = system.run(LIMITS).unwrap();
    assert!(run.drain_complete);
    assert_eq!((run.tick, run.events), (200, 201));
    assert!(polls.get() < run.events);
}

#[test]
fn functional_notification_observes_an_earlier_in_flight_ram_write() {
    use gem5rs::memory::{Route, Target};
    struct Doorbell;
    impl MemoryTarget for Doorbell {
        fn try_send(
            &mut self,
            id: TargetRequestId,
            _: usize,
            _: &Request,
            ctx: &mut TargetContext,
        ) -> Result<TargetSend, String> {
            ctx.complete(
                id,
                TargetCompletion::Functional(Box::new(|memory| {
                    let mut byte = [0];
                    memory.read(PhysicalAddress(0), &mut byte).unwrap();
                    ResponseResult::ReadData(byte.into())
                })),
            );
            Ok(TargetSend::Accepted)
        }
        fn advance(&mut self, _: &mut TargetContext) -> Result<(), String> {
            Ok(())
        }
        fn pending_work(&self) -> usize {
            0
        }
    }
    let mut source = ScriptSource {
        actions: vec![write(0, 1, 0, &[42]), read(1, 2, 64, 1)],
        ..Default::default()
    };
    let mut system = System::new(vec![0]).unwrap();
    system
        .mount(Route {
            base: 0,
            target: Target::FixedRam {
                size_bytes: 64,
                latency: 10,
                capacity: 1,
                bandwidth: None,
                issue_interval: Tick(0),
            },
        })
        .unwrap();
    system
        .mount(MemoryMount::device(PhysicalAddress(64), 4, Doorbell))
        .unwrap();
    system.add_source(0, 0, &mut source).unwrap();
    let run = system.run(LIMITS).unwrap();
    assert_eq!(run.stop, StopReason::Idle);
    assert!(run.drain_complete);
    assert_eq!(source.received.len(), 2);
    assert_eq!(source.received[1].2, ResponseResult::ReadData([42].into()));
}
