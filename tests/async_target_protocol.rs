use gem5rs::address::PhysicalAddress;
use gem5rs::clock::Tick;
use gem5rs::memory::{
    MemoryTarget, Operation, Request, ResponseResult, RunLimits, Source, SourceAction, SourceEvent,
    SourceId, StopReason, System, TargetCompletion, TargetContext, TargetRequestId, TargetSend,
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
    system.add_target(0, 16, target).unwrap();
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
        .add_target(0, 16, SyncWriteTarget { in_try_send })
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
        .add_target(0, 16, DuplicateTarget { pending: None })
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
        .add_target(0, 16, UnknownIdTarget { pending: None })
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
        .add_target(
            0,
            16,
            RefreshingTarget {
                period: 4,
                refreshes: refreshes.clone(),
                pending: Vec::new(),
            },
        )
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
        .add_target(
            0,
            16,
            ContendedAsyncTarget {
                in_flight: None,
                retry_armed: false,
                accepted_sources: accepted.clone(),
            },
        )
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
    let mut cpu = gem5rs::cpu::BlockingCore::new(0, 256, 1);
    let mut dma_like = ScriptSource {
        actions: vec![
            write(0, 0, 128, &0x1122_3344_u32.to_le_bytes()),
            read(3, 1, 128, 4),
        ],
        ..ScriptSource::default()
    };

    let mut system = System::new(vec![0, 1]).unwrap();
    system
        .add_target(
            0,
            256,
            SharedAsyncRam {
                bytes: vec![0; 256],
                in_flight: None,
                retry_armed: false,
                accepted_sources: accepted.clone(),
            },
        )
        .unwrap();
    system
        .add_route(gem5rs::memory::Route {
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
fn staggered_arrivals_during_fixed_target_pacing_do_not_incur_spurious_rejections() {
    let mut staggered = ScriptSource {
        actions: vec![read(0, 0, 0, 8), read(2, 1, 8, 8)],
        ..ScriptSource::default()
    };
    let mut system = System::new(vec![0]).unwrap();
    system
        .add_route(gem5rs::memory::Route {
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

const DRAM_LIMITS: RunLimits = RunLimits {
    events: 100_000,
    ticks: 30_000_000,
};

fn ramulator_ram(size_bytes: usize) -> gem5rs::memory::Route {
    use gem5rs::memory::ramulator::RamulatorPreset;
    use gem5rs::memory::{Route, Target};

    Route {
        base: 0,
        target: Target::Ramulator {
            size_bytes,
            ticks_per_second: 1_000_000_000_000,
            preset: RamulatorPreset::Ddr4_2400r1ch,
        },
    }
}

#[test]
fn ramulator_rejects_a_route_larger_than_the_dram_geometry() {
    let mut system = System::new(vec![0]).unwrap();
    let error = system
        .add_route(ramulator_ram(8 * 1024 * 1024 * 1024 + 1))
        .unwrap_err();
    assert!(error.contains("exceeds Ramulator capacity"));
    system.add_route(ramulator_ram(4096)).unwrap();
}

#[test]
fn ramulator_aggregates_cross_burst_requests_and_preserves_acceptance_order() {
    let mut writer = ScriptSource {
        actions: vec![write(0, 0, 0, &[0x55; 128]), write(0, 1, 0, &[0x66; 128])],
        ..ScriptSource::default()
    };
    let mut reader = ScriptSource {
        actions: vec![read(833, 0, 0, 128)],
        ..ScriptSource::default()
    };
    let mut system = System::new(vec![0, 1]).unwrap();
    system.add_route(ramulator_ram(4096)).unwrap();
    system.add_source(0, 0, &mut writer).unwrap();
    system.add_source(1, 0, &mut reader).unwrap();
    let result = system.run(DRAM_LIMITS).unwrap();

    assert_eq!(result.stop, StopReason::Idle);
    assert!(result.drain_complete);
    assert_eq!(writer.received.len(), 2);
    assert!(
        writer
            .received
            .iter()
            .all(|(_, _, r)| *r == ResponseResult::WriteAck)
    );
    assert_eq!(
        reader.received[0].2,
        ResponseResult::ReadData(vec![0x66; 128].into())
    );
    let dram = &result.layers["dram/0x0"];
    assert_eq!(dram["read_bursts"], 2);
    assert_eq!(dram["write_bursts"], 4);
    assert_eq!(dram["completed_bursts"], 6);
    assert_eq!(dram["synchronous_completions"], 2);
}

#[test]
fn ramulator_retries_saturated_controller_and_drains_all_accepted_requests() {
    let mut source = ScriptSource {
        actions: (0..80).map(|id| read(0, id, id * 128, 128)).collect(),
        ..ScriptSource::default()
    };
    let mut system = System::new(vec![0]).unwrap();
    system.add_route(ramulator_ram(16 * 1024)).unwrap();
    system.add_source(0, 0, &mut source).unwrap();
    let result = system.run(DRAM_LIMITS).unwrap();

    assert_eq!(result.stop, StopReason::Idle);
    assert!(result.drain_complete);
    assert_eq!(result.outstanding, 0);
    assert_eq!(source.received.len(), 80);
    assert!(
        source
            .received
            .iter()
            .all(|(_, _, r)| *r == ResponseResult::ReadData(vec![0; 128].into()))
    );
    let dram = &result.layers["dram/0x0"];
    assert_eq!(dram["read_bursts"], 160);
    assert_eq!(dram["completed_bursts"], 160);
    assert!(dram["rejected_bursts"] > 0);
    assert!(result.stats.retries > 0);
}

#[test]
fn ramulator_retries_a_partially_accepted_write_without_replaying_the_parent() {
    let payload = [0x5a; 32 * 64 + 1];
    let last_byte = (payload.len() - 1) as u64;
    let mut source = ScriptSource {
        actions: vec![write(0, 0, 0, &payload), read(0, 1, last_byte, 1)],
        ..ScriptSource::default()
    };
    let mut system = System::new(vec![0]).unwrap();
    system.add_route(ramulator_ram(4096)).unwrap();
    system.add_source(0, 0, &mut source).unwrap();
    let run = system.run(DRAM_LIMITS).unwrap();

    assert_eq!(run.stop, StopReason::Idle);
    assert!(run.drain_complete);
    assert_eq!(run.outstanding, 0);
    let [write, read] = run.transactions.as_slice() else {
        panic!("expected one parent write and one competing read");
    };
    assert_eq!(write.accepted_at, Some(0));
    assert!(write.retries.is_empty());
    assert!(read.accepted_at.unwrap() > 0);
    assert!(!read.retries.is_empty());
    assert!(read.delivered_at.unwrap() < write.delivered_at.unwrap());
    assert_eq!(
        source.received,
        [
            (
                read.delivered_at.unwrap(),
                1,
                ResponseResult::ReadData(vec![0x5a].into())
            ),
            (write.delivered_at.unwrap(), 0, ResponseResult::WriteAck),
        ]
    );
    let dram = &run.layers["dram/0x0"];
    assert!(dram["rejected_bursts"] > 0);
    assert_eq!(dram["write_bursts"], 33);
    assert_eq!(dram["read_bursts"], 1);
    assert_eq!(dram["completed_bursts"], 34);
}

#[test]
fn ramulator_enforces_both_read_write_turnarounds_on_an_open_row() {
    let tck = 833;
    let read_latency = 20 * tck;
    let command_ticks = |read_cycle, write_cycle| {
        let mut source = ScriptSource {
            actions: vec![
                read(0, 0, 128, 1),
                read(read_cycle * tck, 1, 0, 1),
                write(write_cycle * tck, 2, 64, &[0x5a]),
            ],
            ..ScriptSource::default()
        };
        let mut system = System::new(vec![0]).unwrap();
        system.add_route(ramulator_ram(4096)).unwrap();
        system.add_source(0, 0, &mut source).unwrap();
        let run = system.run(DRAM_LIMITS).unwrap();
        assert!(run.drain_complete);
        assert_eq!(run.layers["dram/0x0"]["synchronous_completions"], 0);
        let read_command = run.transactions[1].completed_at.unwrap() - read_latency;
        let write_command = run.transactions[2].completed_at.unwrap();
        (read_command, write_command)
    };

    let (read, write) = command_ticks(100, 102);
    assert_eq!(write, read + 10 * tck);
    let (read, write) = command_ticks(102, 100);
    assert_eq!(read, write + 25 * tck);
}

#[test]
fn ramulator_preserves_row_bank_and_refresh_timing() {
    let run = |second_at, second_address| {
        let mut source = ScriptSource {
            actions: vec![read(0, 0, 0, 1), read(second_at, 1, second_address, 1)],
            ..ScriptSource::default()
        };
        let mut system = System::new(vec![0]).unwrap();
        system.add_route(ramulator_ram(256 * 1024)).unwrap();
        system.add_source(0, 0, &mut source).unwrap();
        let run = system.run(DRAM_LIMITS).unwrap();
        assert!(run.drain_complete);
        source.received.sort_by_key(|(_, id, _)| *id);
        [source.received[0].0, source.received[1].0]
    };

    let warm = 100 * 833;
    let row_hit = run(warm, 64)[1];
    let another_bank = run(warm, 8192)[1];
    let row_conflict = run(warm, 131072)[1];
    assert!(row_hit < another_bank && another_bank < row_conflict);
    let serial = run(0, 131072);
    let parallel = run(0, 8192);
    assert!(parallel.into_iter().max() < serial.into_iter().max());

    let refresh = 9363 * 833;
    let before_refresh = run(refresh - (100 * 833), 64)[1] - (refresh - 100 * 833);
    let at_refresh = run(refresh, 64)[1] - refresh;
    assert!(at_refresh >= before_refresh + 421 * 833);
}

#[test]
fn ramulator_rejected_write_leaves_functional_memory_untouched() {
    let mut source = ScriptSource {
        actions: (0..33)
            .map(|id| write(0, id, id * 64, &[0x42; 64]))
            .chain([read(0, 33, 32 * 64, 64), read(1_000_000, 34, 32 * 64, 64)])
            .collect(),
        ..ScriptSource::default()
    };
    let mut system = System::new(vec![0]).unwrap();
    system.add_route(ramulator_ram(4096)).unwrap();
    system.add_source(0, 0, &mut source).unwrap();
    assert!(system.run(DRAM_LIMITS).unwrap().drain_complete);
    assert_eq!(
        source
            .received
            .iter()
            .find(|(_, id, _)| *id == 33)
            .unwrap()
            .2,
        ResponseResult::ReadData(vec![0; 64].into())
    );
    assert_eq!(
        source
            .received
            .iter()
            .find(|(_, id, _)| *id == 34)
            .unwrap()
            .2,
        ResponseResult::ReadData(vec![0x42; 64].into())
    );
}

#[test]
fn ramulator_exit_waits_for_write_bus_after_controller_ack() {
    use gem5rs::memory::{Route, Target};

    let mut source = ScriptSource {
        actions: vec![write(0, 0, 0, &[0x42]), write(20 * 833, 1, 4096, &[0])],
        ..ScriptSource::default()
    };
    let mut system = System::new(vec![0]).unwrap();
    system.add_route(ramulator_ram(4096)).unwrap();
    system
        .add_route(Route {
            base: 4096,
            target: Target::ExitMmio {
                width: 1,
                latency: 1,
            },
        })
        .unwrap();
    system.add_source(0, 0, &mut source).unwrap();
    let result = system.run(DRAM_LIMITS).unwrap();
    assert_eq!(result.stop, StopReason::Exit(0));
    assert!(result.drain_complete);
    let ack = source
        .received
        .iter()
        .find(|(_, id, _)| *id == 0)
        .unwrap()
        .0;
    assert!(result.measurement_end < ack + (12 + 4) * 833);
    assert!(result.tick >= ack + (12 + 4) * 833);
}

#[test]
fn ramulator_functional_storage_preserves_atomic_results_and_reservation_invalidation() {
    use gem5rs::memory::{AtomicKind, AtomicWidth, Route, Target};
    let atomic = |at, id, kind, operand| SourceAction::Send {
        at,
        id,
        address: PhysicalAddress(0),
        operation: Operation::Atomic {
            kind,
            width: AtomicWidth::Double,
            operand,
        },
    };
    let mut first = ScriptSource {
        actions: vec![
            atomic(0, 0, AtomicKind::LoadReserved, 0),
            atomic(3000, 1, AtomicKind::StoreConditional, 99),
            atomic(5000, 2, AtomicKind::Add, 1),
            read(6000, 3, 0, 8),
        ],
        ..ScriptSource::default()
    };
    let mut second = ScriptSource {
        actions: vec![
            write(1000, 0, 4096, &[0x11]),
            write(2000, 1, 0, &42_u64.to_le_bytes()),
        ],
        ..ScriptSource::default()
    };
    let mut system = System::new(vec![0, 1]).unwrap();
    system.add_route(ramulator_ram(4096)).unwrap();
    system
        .add_route(Route {
            base: 4096,
            target: Target::FixedRam {
                size_bytes: 4096,
                latency: 2,
                capacity: 1,
                issue_interval: Tick(0),
                bandwidth: None,
            },
        })
        .unwrap();
    system.load_ram(0, &7_u64.to_le_bytes()).unwrap();
    system.add_source(0, 0, &mut first).unwrap();
    system.add_source(1, 0, &mut second).unwrap();
    let result = system.run(DRAM_LIMITS).unwrap();
    assert!(result.drain_complete);
    first.received.sort_by_key(|(_, id, _)| *id);
    for ((_, _, response), expected) in first.received.iter().zip([7_u64, 1, 42, 43]) {
        assert_eq!(
            *response,
            ResponseResult::ReadData(expected.to_le_bytes().to_vec().into())
        );
    }
    assert_eq!(first.received.len(), 4);
}
