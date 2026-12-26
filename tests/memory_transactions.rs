use gem5rs::clock::Tick;
use gem5rs::memory::{
    Fault, FixedDevice, FixedTarget, MemoryMount, Operation, Request, ResponseResult, Route,
    RunLimits, RunResult, Source, SourceAction, SourceEvent, SourceId, StopReason, System, Target,
    TargetCompletion, TargetSend, Transaction,
};
use std::num::NonZeroU64;

#[path = "memory_transactions/atomic.rs"]
mod atomic;

const LIMITS: RunLimits = RunLimits {
    events: 100,
    ticks: 100,
};

#[derive(Default)]
struct Probe {
    actions: Vec<SourceAction>,
    admissions: Vec<(Tick, SourceId, u64, TargetSend)>,
    received: Vec<(u64, SourceId, u64, ResponseResult)>,
}

impl Source for Probe {
    fn on_admission(&mut self, at: Tick, request: &Request, outcome: TargetSend) {
        self.admissions
            .push((at, request.source, request.id, outcome));
    }

    fn request_window(&self) -> std::num::NonZeroUsize {
        std::num::NonZeroUsize::new(self.actions.len().max(1)).unwrap()
    }
    fn on_event(&mut self, at: u64, event: SourceEvent) -> Vec<SourceAction> {
        match event {
            SourceEvent::Wake => std::mem::take(&mut self.actions),
            SourceEvent::Response(response) => {
                self.received
                    .push((at, response.source, response.id, response.result));
                Vec::new()
            }
        }
    }
}

fn fixed(size_bytes: usize, latency: u64, capacity: usize) -> Target {
    Target::FixedRam {
        bandwidth: None,
        issue_interval: gem5rs::clock::Tick(0),
        size_bytes,
        latency,
        capacity,
    }
}

fn send(at: u64, id: u64, address: u64, operation: Operation) -> SourceAction {
    SourceAction::Send {
        at,
        id,
        address: gem5rs::address::PhysicalAddress(address),
        operation,
    }
}

fn read(at: u64, id: u64, address: u64, size: usize) -> SourceAction {
    send(at, id, address, Operation::Read { size })
}

fn write(at: u64, id: u64, address: u64, data: &[u8]) -> SourceAction {
    send(
        at,
        id,
        address,
        Operation::Write {
            data: data.to_vec(),
        },
    )
}

fn record(run: &RunResult, source: SourceId, id: u64) -> &Transaction {
    run.transactions
        .iter()
        .find(|tx| tx.request.source == source && tx.request.id == id)
        .unwrap()
}

#[test]
fn stopped_transactions_preserve_issue_order() {
    for trace in [false, true] {
        let ports = [usize::MAX - 1, 3];
        let mut first = Probe {
            actions: (0..24).rev().map(|id| read(100 + id, id, 0, 1)).collect(),
            ..Probe::default()
        };
        let mut second = Probe {
            actions: (0..24).rev().map(|id| read(100 + id, id, 0, 1)).collect(),
            ..Probe::default()
        };
        let mut system = System::new(ports.to_vec()).unwrap().with_trace(trace);
        system.add_source(ports[0], 0, &mut first).unwrap();
        system.add_source(ports[1], 0, &mut second).unwrap();
        let run = system
            .run(RunLimits {
                events: 2,
                ticks: 200,
            })
            .unwrap();
        assert_eq!(run.stop, StopReason::EventLimit);
        let expected: Vec<_> = ports
            .into_iter()
            .flat_map(|port| (0..24).rev().map(move |id| (port, id)))
            .collect();
        let actual: Vec<_> = run
            .transactions
            .iter()
            .map(|tx| (tx.request.source, tx.request.id))
            .collect();
        assert_eq!(actual, expected);
    }
}

#[test]
fn untraced_delivery_transfers_the_targets_owned_response_buffer() {
    struct BufferedTarget(Option<Vec<u8>>);

    impl FixedDevice for BufferedTarget {
        fn select_lane(&self, _: usize, _: &Request) -> Result<usize, Fault> {
            Ok(0)
        }

        fn service_latency(&self, _: Tick, _: usize, _: &Request) -> NonZeroU64 {
            NonZeroU64::new(7).unwrap()
        }

        fn complete(&mut self, _: Tick, _: usize, _: &Request) -> TargetCompletion {
            TargetCompletion::Respond(ResponseResult::ReadData(self.0.take().unwrap().into()))
        }
    }

    for trace in [false, true] {
        let data = vec![0xa5; 4096];
        let allocation = data.as_ptr();
        let mut source = Probe {
            actions: vec![read(0, 0, 0, data.len())],
            ..Probe::default()
        };
        let mut system = System::new(vec![0]).unwrap().with_trace(trace);
        system
            .mount(MemoryMount::device(
                gem5rs::address::PhysicalAddress(0),
                data.len(),
                FixedTarget::new(&[1], BufferedTarget(Some(data))).unwrap(),
            ))
            .unwrap();
        system.add_source(0, 0, &mut source).unwrap();
        let run = system.run(LIMITS).unwrap();
        let [(at, _, _, ResponseResult::ReadData(received))] = source.received.as_slice() else {
            panic!("expected one read response");
        };
        assert_eq!(*at, 7);
        assert_eq!(received.as_slice(), &[0xa5; 4096]);
        if trace {
            assert_eq!(
                record(&run, 0, 0).result,
                Some(ResponseResult::ReadData(received.clone()))
            );
        } else {
            assert_eq!(received.as_ptr(), allocation);
            assert!(run.transactions.is_empty());
        }
    }
}

#[test]
fn external_ram_replacement_preserves_data_and_uses_its_own_service_times() {
    struct ExternalRam([u8; 2]);

    impl FixedDevice for ExternalRam {
        fn select_lane(&self, _offset: usize, _request: &Request) -> Result<usize, Fault> {
            Ok(0)
        }

        fn service_latency(&self, _at: Tick, _offset: usize, request: &Request) -> NonZeroU64 {
            NonZeroU64::new(match request.operation {
                Operation::Write { .. } => 3,
                _ => 5,
            })
            .unwrap()
        }

        fn complete(&mut self, _at: Tick, offset: usize, request: &Request) -> TargetCompletion {
            TargetCompletion::Respond(match &request.operation {
                Operation::Write { data } => {
                    self.0[offset..offset + data.len()].copy_from_slice(data);
                    ResponseResult::WriteAck
                }
                Operation::Read { size } | Operation::Fetch { size } => {
                    ResponseResult::ReadData(self.0[offset..offset + size].to_vec().into())
                }
                Operation::Atomic { .. }
                | Operation::PageTableRead
                | Operation::CompareExchange { .. } => {
                    ResponseResult::Fault(Fault::InvalidMmioAccess)
                }
            })
        }

        fn initialize(&mut self, offset: usize, data: &[u8]) -> Result<(), String> {
            self.0[offset..offset + data.len()].copy_from_slice(data);
            Ok(())
        }
    }

    for (external, write_at, read_at) in [(false, 10, 20), (true, 3, 8)] {
        let mut writer = Probe {
            actions: vec![write(0, 0, 32, b"Z")],
            ..Probe::default()
        };
        let mut reader = Probe {
            actions: vec![read(0, 0, 32, 2)],
            ..Probe::default()
        };
        let mut machine = System::new(vec![0, 1]).unwrap();
        if external {
            machine
                .mount(MemoryMount::device(
                    gem5rs::address::PhysicalAddress(32),
                    2,
                    FixedTarget::new(&[1], ExternalRam([0; 2])).unwrap(),
                ))
                .unwrap();
        } else {
            machine
                .mount(Route {
                    base: 32,
                    target: fixed(2, 10, 1),
                })
                .unwrap();
        }
        machine.load_ram(33, b"!").unwrap();
        machine.add_source(0, 0, &mut writer).unwrap();
        machine.add_source(1, 0, &mut reader).unwrap();
        let run = machine.run(LIMITS).unwrap();

        let read = record(&run, 1, 0);
        assert_eq!(read.attempts, [0, write_at]);
        assert_eq!(
            (read.accepted_at, read.completed_at),
            (Some(write_at), Some(read_at))
        );
        assert_eq!(
            writer.received,
            [(write_at, 0, 0, ResponseResult::WriteAck)]
        );
        assert_eq!(
            reader.received,
            [(
                read_at,
                1,
                0,
                ResponseResult::ReadData(b"Z!".to_vec().into())
            )]
        );
    }
}

#[test]
fn two_sources_contend_at_zero_in_explicit_port_order() {
    for registration in [[40, 3], [3, 40]] {
        let mut writer = Probe {
            actions: vec![write(0, 0, 0, b"A")],
            ..Probe::default()
        };
        let mut reader = Probe {
            actions: vec![read(0, 0, 0, 1)],
            ..Probe::default()
        };
        let mut machine = System::new(vec![40, 3]).unwrap();
        machine
            .mount(Route {
                base: 0,
                target: fixed(16, 10, 1),
            })
            .unwrap();
        let mut sources = [(40, &mut writer), (3, &mut reader)];
        if registration == [3, 40] {
            sources.swap(0, 1);
        }
        for (id, source) in sources {
            machine.add_source(id, 0, source).unwrap();
        }
        let run = machine.run(LIMITS).unwrap();
        assert_eq!(
            (run.stop.clone(), run.tick, run.transactions.len()),
            (StopReason::Idle, 20, 2)
        );
        let a = record(&run, 40, 0);
        assert_eq!((a.accepted_at, a.completed_at), (Some(0), Some(10)));
        assert_eq!(a.attempts, [0]);
        let b = record(&run, 3, 0);
        assert_eq!((b.accepted_at, b.completed_at), (Some(10), Some(20)));
        assert_eq!(b.attempts, [0, 10]);
        assert_eq!(b.retries, [10]);
        assert_eq!(writer.received, [(10, 40, 0, ResponseResult::WriteAck)]);
        assert_eq!(
            reader.received,
            [(20, 3, 0, ResponseResult::ReadData(b"A".to_vec().into()))]
        );
    }
}

#[test]
fn retry_waits_for_sender_edge_without_holding_an_idle_target() {
    let mut sender = Probe {
        actions: vec![read(0, 0, 0, 1), read(0, 1, 0, 1)],
        ..Probe::default()
    };
    let mut other = Probe {
        actions: vec![read(6, 0, 0, 1)],
        ..Probe::default()
    };
    let mut system = System::new(vec![0, 1]).unwrap();
    system
        .mount(Route {
            base: 0,
            target: fixed(8, 5, 1),
        })
        .unwrap();
    system.add_source(0, 0, &mut sender).unwrap();
    system.add_source(1, 0, &mut other).unwrap();
    system
        .set_input_clock(0, gem5rs::clock::CpuClock::new(Tick(4)).unwrap())
        .unwrap();
    let run = system.run(LIMITS).unwrap();
    assert_eq!(record(&run, 1, 0).accepted_at, Some(6));
    assert_eq!(record(&run, 0, 1).attempts, [0, 8, 12]);
    assert_eq!(record(&run, 0, 1).delivered_at, Some(20));
    assert!(run.drain_complete);
}

#[test]
fn retry_can_lose_again_and_round_robin_rotates_between_ports() {
    // The first two grants are A's write and B's read. A's pending write
    // changes the byte only at tick 30, so B still reads A at tick 20.
    let mut a = Probe {
        actions: vec![write(0, 0, 0, b"A"), write(0, 1, 0, b"B")],
        ..Probe::default()
    };
    let mut b = Probe {
        actions: vec![read(0, 0, 0, 1), read(0, 1, 0, 1)],
        ..Probe::default()
    };
    let mut machine = System::new(vec![0, 1]).unwrap();
    machine
        .mount(Route {
            base: 0,
            target: fixed(16, 10, 1),
        })
        .unwrap();
    machine.add_source(0, 0, &mut a).unwrap();
    machine.add_source(1, 0, &mut b).unwrap();
    let run = machine.run(LIMITS).unwrap();
    let pending_write = record(&run, 0, 1);
    assert_eq!(pending_write.attempts, [0, 10, 20]);
    assert_eq!(pending_write.retries, [10, 20]);
    assert_eq!(pending_write.accepted_at, Some(20));
    let queued_read = record(&run, 1, 1);
    assert_eq!(queued_read.attempts, [10, 20, 30]);
    assert_eq!(queued_read.retries, [20, 30]);
    assert_eq!(run.stats.rejected, 5);
    assert_eq!(run.stats.retries, 5);
    assert_eq!(
        a.received,
        [
            (10, 0, 0, ResponseResult::WriteAck),
            (30, 0, 1, ResponseResult::WriteAck)
        ]
    );
    assert_eq!(
        b.received,
        [
            (20, 1, 0, ResponseResult::ReadData(b"A".to_vec().into())),
            (40, 1, 1, ResponseResult::ReadData(b"B".to_vec().into())),
        ]
    );
}

#[test]
fn reads_sample_at_acceptance_after_an_earlier_accepted_write() {
    let mut source = Probe {
        actions: vec![read(0, 0, 0, 1), write(3, 1, 0, b"X"), read(4, 2, 0, 1)],
        ..Probe::default()
    };
    let mut machine = System::new(vec![0]).unwrap();
    machine
        .mount(Route {
            base: 0,
            target: fixed(16, 10, 3),
        })
        .unwrap();
    machine.load_ram(0, b"A").unwrap();
    machine.add_source(0, 0, &mut source).unwrap();
    let run = machine.run(LIMITS).unwrap();
    assert_eq!(
        (
            record(&run, 0, 2).accepted_at,
            record(&run, 0, 2).completed_at
        ),
        (Some(4), Some(14))
    );
    assert_eq!(
        source.received,
        [
            (10, 0, 0, ResponseResult::ReadData(b"A".to_vec().into())),
            (13, 0, 1, ResponseResult::WriteAck),
            (14, 0, 2, ResponseResult::ReadData(b"X".to_vec().into())),
        ]
    );
}

#[test]
fn two_banks_keep_data_and_overlap_different_banks_only() {
    let targets = [
        fixed(32, 10, 1),
        Target::BankedRam {
            size_bytes: 32,
            latency: 10,
            bank_bytes: 8,
        },
    ];
    for (target, second_at, third_at) in [(targets[0], 20, 30), (targets[1], 10, 20)] {
        let mut a = Probe {
            actions: vec![read(0, 0, 32, 1), read(0, 1, 48, 1)],
            ..Probe::default()
        };
        let mut b = Probe {
            actions: vec![read(0, 0, 40, 1)],
            ..Probe::default()
        };
        let mut machine = System::new(vec![0, 1]).unwrap();
        machine.mount(Route { base: 32, target }).unwrap();
        machine.load_ram(32, b"A").unwrap();
        machine.load_ram(40, b"B").unwrap();
        machine.load_ram(48, b"C").unwrap();
        machine.add_source(0, 0, &mut a).unwrap();
        machine.add_source(1, 0, &mut b).unwrap();
        let run = machine.run(LIMITS).unwrap();
        assert_eq!(run.tick, third_at);
        assert_eq!(
            a.received,
            [
                (10, 0, 0, ResponseResult::ReadData(b"A".to_vec().into())),
                (
                    third_at,
                    0,
                    1,
                    ResponseResult::ReadData(b"C".to_vec().into())
                ),
            ]
        );
        assert_eq!(
            b.received,
            [(
                second_at,
                1,
                0,
                ResponseResult::ReadData(b"B".to_vec().into())
            )]
        );
    }
}

#[test]
fn invalid_accesses_return_faults_and_keep_both_routes_intact() {
    let mut source = Probe {
        actions: vec![
            write(0, 0, 2, b"XXXX"),
            write(0, 1, u64::MAX, b"XX"),
            write(0, 2, 6, b"X"),
            write(0, 3, 1, b"XX"),
            read(0, 4, 0, 0),
            send(2, 5, 0, Operation::Fetch { size: 4 }),
            read(2, 6, 4, 2),
        ],
        ..Probe::default()
    };
    let mut machine = System::new(vec![0]).unwrap();
    machine
        .mount(Route {
            base: 4,
            target: fixed(2, 3, 1),
        })
        .unwrap();
    machine
        .mount(Route {
            base: 0,
            target: fixed(4, 3, 1),
        })
        .unwrap();
    assert_eq!(
        machine.load_ram(2, b"XXXX"),
        Err("RAM initialization at 0x2: CrossesRoute".into())
    );
    machine.load_ram(0, b"ABCD").unwrap();
    machine.load_ram(4, b"EF").unwrap();
    machine.add_source(0, 0, &mut source).unwrap();
    machine.run(LIMITS).unwrap();
    assert_eq!(
        source.received,
        [
            (1, 0, 0, ResponseResult::Fault(Fault::CrossesRoute)),
            (1, 0, 1, ResponseResult::Fault(Fault::AddressOverflow)),
            (1, 0, 2, ResponseResult::Fault(Fault::Unmapped)),
            (1, 0, 3, ResponseResult::Fault(Fault::Misaligned)),
            (1, 0, 4, ResponseResult::Fault(Fault::ZeroSize)),
            (5, 0, 5, ResponseResult::ReadData(b"ABCD".to_vec().into())),
            (5, 0, 6, ResponseResult::ReadData(b"EF".to_vec().into())),
        ]
    );
}

#[test]
fn response_drives_exit_write_and_ack_drives_commit() {
    #[derive(Default)]
    struct Core {
        committed_at: Option<u64>,
    }

    impl Source for Core {
        fn on_event(&mut self, at: u64, event: SourceEvent) -> Vec<SourceAction> {
            match event {
                SourceEvent::Wake => vec![read(at, 0, 0, 1)],
                SourceEvent::Response(response) => match (response.id, response.result) {
                    (0, ResponseResult::ReadData(code)) => vec![write(at, 0, 16, &[code[0], 0x12])],
                    (0, ResponseResult::WriteAck) => {
                        self.committed_at = Some(at);
                        vec![SourceAction::Stop("callback completed".into())]
                    }
                    other => panic!("unexpected response: {other:?}"),
                },
            }
        }
    }

    let mut core = Core::default();
    let mut machine = System::new(vec![0]).unwrap();
    machine
        .mount(Route {
            base: 0,
            target: fixed(8, 3, 1),
        })
        .unwrap();
    machine
        .mount(Route {
            base: 16,
            target: Target::ExitMmio {
                width: 2,
                latency: 7,
            },
        })
        .unwrap();
    machine.load_ram(0, &[0x34]).unwrap();
    machine.add_source(0, 0, &mut core).unwrap();
    let run = machine.run(LIMITS).unwrap();
    assert_eq!(
        (core.committed_at, run.stop, run.tick),
        (Some(10), StopReason::Exit(0x1234), 10)
    );
    assert_eq!(
        run.transactions
            .iter()
            .map(|tx| (tx.accepted_at, tx.completed_at))
            .collect::<Vec<_>>(),
        [(Some(0), Some(3)), (Some(3), Some(10)),]
    );
}

#[test]
fn exit_latches_once_and_accepted_transactions_still_get_responses() {
    let mut source = Probe {
        actions: vec![
            read(0, 0, 16, 2),
            write(0, 1, 16, &[7, 0]),
            write(0, 2, 16, &[8, 0]),
            write(0, 3, 32, &[9, 0]),
        ],
        ..Probe::default()
    };
    let mut other = Probe {
        actions: vec![write(0, 4, 32, &[10, 0])],
        ..Probe::default()
    };
    let mut machine = System::new(vec![0, 1]).unwrap();
    for (base, latency) in [(16, 3), (32, 4)] {
        machine
            .mount(Route {
                base,
                target: Target::ExitMmio { width: 2, latency },
            })
            .unwrap();
    }
    machine.add_source(0, 0, &mut source).unwrap();
    machine.add_source(1, 0, &mut other).unwrap();
    let run = machine.run(LIMITS).unwrap();
    assert_eq!((run.stop.clone(), run.tick), (StopReason::Exit(7), 4));
    assert_eq!(record(&run, 0, 2).attempts, [0]);
    assert_eq!(record(&run, 0, 2).accepted_at, None);
    assert!(record(&run, 0, 3).attempts.is_empty());
    assert_eq!(record(&run, 0, 3).withdrawn_at, Some(3));
    assert_eq!(
        other.received,
        [(4, 1, 4, ResponseResult::Fault(Fault::ExitAlreadyRequested))]
    );
    assert_eq!(
        source.received,
        [
            (1, 0, 0, ResponseResult::Fault(Fault::InvalidMmioAccess)),
            (3, 0, 1, ResponseResult::WriteAck),
        ]
    );
}

#[test]
fn tick_budget_preserves_partial_transaction_timing() {
    let mut source = Probe {
        actions: vec![write(0, 0, 0, b"X")],
        ..Probe::default()
    };
    let mut machine = System::new(vec![0]).unwrap();
    machine
        .mount(Route {
            base: 0,
            target: fixed(16, 10, 1),
        })
        .unwrap();
    machine.add_source(0, 0, &mut source).unwrap();
    let run = machine.run(RunLimits { ticks: 9, ..LIMITS }).unwrap();
    assert_eq!(
        (run.stop.clone(), run.tick, run.events),
        (StopReason::TickLimit, 9, 3)
    );
    assert_eq!(
        (
            record(&run, 0, 0).accepted_at,
            record(&run, 0, 0).completed_at
        ),
        (Some(0), None)
    );
    assert!(source.received.is_empty());
}

#[test]
fn simultaneous_source_stops_follow_port_order_across_registrations() {
    for order in [[3, 5], [5, 3]] {
        let mut system = System::new(vec![5, 3]).unwrap();
        for id in order {
            system
                .add_source(
                    id,
                    7,
                    Probe {
                        actions: vec![SourceAction::Stop(format!("stop {id}"))],
                        ..Probe::default()
                    },
                )
                .unwrap();
        }
        let run = system.run(LIMITS).unwrap();
        assert_eq!(
            run.stop,
            StopReason::SourceStopped {
                source: 5,
                reason: "stop 5".into()
            }
        );
        assert_eq!((run.events, run.tick), (1, 7));
    }
}

#[test]
fn request_window_rejects_unbounded_source_bursts() {
    let mut source = Probe {
        actions: vec![read(0, 0, 0, 1), read(0, 1, 0, 1)],
        ..Probe::default()
    };
    let mut system = System::new(vec![0]).unwrap();
    system
        .mount(Route {
            base: 0,
            target: fixed(16, 10, 1),
        })
        .unwrap();
    system
        .set_request_window(0, std::num::NonZeroUsize::new(1).unwrap())
        .unwrap();
    system.add_source(0, 0, &mut source).unwrap();
    assert!(system.run(LIMITS).unwrap_err().contains("request window"));
}

#[test]
fn withdrawn_waiter_cannot_receive_a_late_retry_after_id_reuse() {
    struct Withdraw;
    impl Source for Withdraw {
        fn on_event(&mut self, at: u64, event: SourceEvent) -> Vec<SourceAction> {
            match event {
                SourceEvent::Wake if at == 0 => vec![write(0, 7, 0, b"X"), SourceAction::WakeAt(5)],
                SourceEvent::Wake => vec![
                    SourceAction::Withdraw { id: 7, output: 0 },
                    write(5, 7, 0, b"Y"),
                ],
                _ => vec![],
            }
        }
    }
    let mut blocker = Probe {
        actions: vec![read(0, 0, 0, 1)],
        ..Probe::default()
    };
    let mut system = System::new(vec![0, 1]).unwrap();
    system
        .mount(Route {
            base: 0,
            target: fixed(16, 10, 1),
        })
        .unwrap();
    system.add_source(0, 0, &mut blocker).unwrap();
    system.add_source(1, 0, Withdraw).unwrap();
    let run = system.run(LIMITS).unwrap();
    let requests: Vec<_> = run
        .transactions
        .iter()
        .filter(|tx| tx.request.source == 1)
        .collect();
    assert_eq!(requests.len(), 2);
    assert_eq!(
        requests[0].state(),
        gem5rs::memory::TransactionState::Withdrawn
    );
    assert_eq!(requests[0].completed_at, None);
    assert_eq!(requests[1].delivered_at, Some(20));
    assert_eq!(run.stats.writes, 1);
}

#[test]
fn external_source_cannot_renew_at_the_current_tick() {
    struct Loop;
    impl Source for Loop {
        fn on_event(&mut self, at: u64, _: SourceEvent) -> Vec<SourceAction> {
            vec![SourceAction::WakeAt(at)]
        }
    }
    let mut system = System::new(vec![0]).unwrap();
    system.add_source(0, 0, Loop).unwrap();
    assert!(system.run(LIMITS).unwrap_err().contains("advance time"));
}

#[test]
fn withdrawn_future_arrival_cannot_become_the_reused_request() {
    struct Replace;
    impl Source for Replace {
        fn on_event(&mut self, at: u64, event: SourceEvent) -> Vec<SourceAction> {
            match event {
                SourceEvent::Wake if at == 0 => {
                    vec![
                        write(110, 0, 0, b"X"),
                        SourceAction::WithdrawAt {
                            id: 0,
                            at: Tick(90),
                        },
                        SourceAction::WakeAt(5),
                    ]
                }
                SourceEvent::Wake => vec![
                    SourceAction::Withdraw { id: 0, output: 0 },
                    write(5, 0, 0, b"Y"),
                ],
                _ => vec![],
            }
        }
    }
    for trace in [false, true] {
        let mut system = System::new(vec![0]).unwrap().with_trace(trace);
        system
            .mount(Route {
                base: 0,
                target: fixed(8, 10, 1),
            })
            .unwrap();
        system.add_source(0, 0, Replace).unwrap();
        let run = system.run(LIMITS).unwrap();
        assert_eq!(run.stop, StopReason::Idle);
        assert_eq!(run.stats.writes, 1);
        assert_eq!(run.tick, 15);
        assert_eq!(run.outstanding, 0);
        if trace {
            assert_eq!(run.transactions[0].withdrawn_at, Some(5));
            assert_eq!(run.transactions[1].accepted_at, Some(5));
            assert_eq!(
                run.transactions[1].request.operation,
                Operation::Write {
                    data: b"Y".to_vec()
                }
            );
        }
    }
}

#[test]
fn direct_source_gets_one_decision_per_attempt_even_without_trace() {
    let mut source = Probe {
        actions: vec![read(0, 0, 0, 1), read(1, 1, 0, 1), read(12, 2, 8, 1)],
        ..Probe::default()
    };
    let mut system = System::new(vec![3]).unwrap().with_trace(false);
    system
        .mount(Route {
            base: 0,
            target: fixed(8, 10, 1),
        })
        .unwrap();
    system.add_source(3, 0, &mut source).unwrap();
    let run = system.run(LIMITS).unwrap();
    assert_eq!(
        source.admissions,
        [
            (Tick(0), 3, 0, TargetSend::Accepted),
            (Tick(1), 3, 1, TargetSend::Rejected),
            (Tick(10), 3, 1, TargetSend::Accepted),
            (Tick(12), 3, 2, TargetSend::Fault(Fault::Unmapped)),
        ]
    );
    assert_eq!(source.received.len(), 3);
    assert_eq!(run.stats.accepted, 3);
    assert_eq!(run.outstanding, 0);
}

#[test]
fn response_retry_is_not_delivery_and_cannot_release_a_window_early() {
    use gem5rs::memory::{ResponseAdmission, ResponseOffer};
    struct Busy;
    impl Source for Busy {
        fn try_response(&mut self, _: Tick, _: ResponseOffer<'_>) -> ResponseAdmission {
            ResponseAdmission::RetryAt(Tick(20))
        }
        fn on_event(&mut self, _: u64, event: SourceEvent) -> Vec<SourceAction> {
            assert!(matches!(event, SourceEvent::Wake));
            vec![read(0, 1, 0, 1)]
        }
    }
    let mut system = System::new(vec![0]).unwrap();
    system.add_source(0, 0, Busy).unwrap();
    system
        .mount(Route {
            base: 0,
            target: fixed(4, 2, 1),
        })
        .unwrap();
    let result = system
        .run(RunLimits {
            events: 100,
            ticks: 10,
        })
        .unwrap();
    assert_eq!(result.stop, StopReason::TickLimit);
    assert!(!result.drain_complete);
    assert_eq!(result.outstanding, 1);
    let p = &result.transport_totals["port/0.0"];
    assert_eq!(p["completed"], 1);
    assert_eq!(p["returning_end"], 1);
    assert_eq!(p["delivered"], 0);
    assert_eq!(p["response_rejected"], 1);
    assert_eq!(p["response_retries"], 0);
}

#[test]
fn rejected_responses_preserve_payload_and_block_only_their_return_port() {
    use gem5rs::memory::{ResponseAdmission, ResponseOffer};

    #[derive(Default)]
    struct Receiver {
        attempts: Vec<(u64, u64, bool)>,
        delivered: Vec<(u64, u64, ResponseResult)>,
    }

    impl Source for Receiver {
        fn request_window(&self) -> std::num::NonZeroUsize {
            3.try_into().unwrap()
        }

        fn output(&self, op: &Operation) -> usize {
            usize::from(matches!(op, Operation::Write { .. }))
        }

        fn try_response(&mut self, at: Tick, offer: ResponseOffer<'_>) -> ResponseAdmission {
            self.attempts.push((at.0, offer.request.id, offer.retry));
            if offer.request.id == 1 {
                assert_eq!(offer.result, &ResponseResult::ReadData(vec![0x41].into()));
                if at.0 < 12 {
                    return ResponseAdmission::RetryAt(Tick(at.0 + 1));
                }
            }
            ResponseAdmission::Accepted
        }

        fn on_event(&mut self, at: u64, event: SourceEvent) -> Vec<SourceAction> {
            match event {
                SourceEvent::Wake => {
                    vec![read(0, 1, 0, 1), read(1, 2, 1, 1), write(2, 3, 0, &[0x43])]
                }
                SourceEvent::Response(r) => {
                    self.delivered.push((at, r.id, r.result));
                    Vec::new()
                }
            }
        }
    }

    for trace in [false, true] {
        let mut receiver = Receiver::default();
        let mut system = System::new(vec![0, 1]).unwrap().with_trace(trace);
        system.add_source(0, 0, &mut receiver).unwrap();
        system.bind_output(0, 1, 1).unwrap();
        system
            .set_input_clock(0, gem5rs::clock::CpuClock::new(Tick(4)).unwrap())
            .unwrap();
        system
            .mount(Route {
                base: 0,
                target: fixed(8, 3, 3),
            })
            .unwrap();
        system.load_ram(0, &[0x41, 0x42]).unwrap();
        let run = system
            .run_with_pauses(
                RunLimits {
                    events: 1,
                    ticks: 100,
                },
                |_, _| {
                    Ok(Some(RunLimits {
                        events: 1,
                        ticks: 100,
                    }))
                },
            )
            .unwrap();
        assert_eq!(
            receiver.attempts,
            [
                (4, 1, false),
                (8, 1, true),
                (8, 3, false),
                (12, 1, true),
                (12, 2, false)
            ]
        );
        assert_eq!(
            receiver.delivered,
            [
                (8, 3, ResponseResult::WriteAck),
                (12, 1, ResponseResult::ReadData(vec![0x41].into())),
                (12, 2, ResponseResult::ReadData(vec![0x42].into())),
            ]
        );
        assert_eq!(run.stats.accepted, 3);
        assert_eq!(run.stats.retries, 0);
        assert_eq!(run.transport_totals["port/0.0"]["delivery_ticks"], 17);
        assert_eq!(run.transport_totals["port/0.0"]["response_rejected"], 2);
        assert_eq!(run.transport_totals["port/0.0"]["response_retries"], 2);
        assert_eq!(run.outstanding, 0);
        assert!(run.drain_complete);
    }
}

#[test]
fn admission_probes_are_observational_and_independent_of_tracing() {
    let run = |observe: bool| {
        let mut seen = Vec::new();
        let mut system = System::new(vec![0]).unwrap().with_trace(false);
        if observe {
            system.observe_admissions(|event| {
                seen.push((
                    event.at,
                    event.request.id,
                    event.depth,
                    event.retry,
                    event.outcome,
                ));
            });
        }
        system
            .add_source(
                0,
                0,
                Probe {
                    actions: vec![read(0, 4, 0, 1), read(1, 7, 1, 1)],
                    ..Probe::default()
                },
            )
            .unwrap();
        system
            .mount(Route {
                base: 0,
                target: fixed(4, 5, 1),
            })
            .unwrap();
        (system.run(LIMITS).unwrap(), seen)
    };
    let (observed, seen) = run(true);
    assert_eq!(observed, run(false).0);
    assert_eq!(
        seen,
        [
            (Tick(0), 4, 0, false, TargetSend::Accepted),
            (Tick(1), 7, 0, false, TargetSend::Rejected),
            (Tick(5), 7, 0, true, TargetSend::Accepted),
        ]
    );
}

#[test]
fn conditional_withdrawal_and_retry_are_independent_of_tracing() {
    let execute = |trace| {
        let mut source = Probe {
            actions: vec![
                read(0, 1, 0, 1),
                SourceAction::WithdrawIfPending { id: 1 },
                read(8, 2, 0, 1),
                SourceAction::WithdrawIfPending { id: 2 },
                read(0, 5, 0, 1),
                SourceAction::WithdrawIfPending { id: 5 },
                write(1, 3, 0, b"A"),
                read(2, 4, 0, 1),
            ],
            ..Probe::default()
        };
        let mut system = System::new(vec![0]).unwrap().with_trace(trace);
        system
            .mount(Route {
                base: 0,
                target: fixed(8, 10, 1),
            })
            .unwrap();
        system.add_source(0, 0, &mut source).unwrap();
        (system.run(LIMITS).unwrap(), source.received)
    };
    let (mut run, responses) = execute(true);
    assert_eq!(record(&run, 0, 1).attempts, [0]);
    assert_eq!(record(&run, 0, 1).accepted_at, Some(0));
    assert_eq!(record(&run, 0, 1).withdrawn_at, None);
    assert!(record(&run, 0, 2).attempts.is_empty());
    assert_eq!(record(&run, 0, 2).withdrawn_at, Some(0));
    assert_eq!(record(&run, 0, 5).attempts, [0]);
    assert_eq!(record(&run, 0, 5).withdrawn_at, Some(0));
    assert_eq!(record(&run, 0, 3).attempts, [1, 10]);
    assert_eq!(record(&run, 0, 4).attempts, [10, 20]);
    assert_eq!(record(&run, 0, 4).retries, [20]);
    let port = &run.layers["port/0.0"];
    assert_eq!(port["submitted"], 5);
    assert_eq!(port["first_attempts"], 4);
    assert_eq!(port["accepted"], 3);
    assert_eq!(port["withdrawn"], 2);
    assert_eq!(port["rejected"], 3);
    assert_eq!(port["retries"], 2);
    assert_eq!(port["completed"], 3);
    assert_eq!(port["delivered"], 3);
    assert_eq!(port["invalidated"], 1);
    assert_eq!(port["late_responses"], 1);
    assert_eq!(port["admission_ticks"], 30);
    assert_eq!(port["service_ticks"], 30);
    assert_eq!(port["delivery_ticks"], 0);
    assert_eq!(
        responses,
        [
            (10, 0, 1, ResponseResult::ReadData(vec![0].into())),
            (20, 0, 3, ResponseResult::WriteAck),
            (30, 0, 4, ResponseResult::ReadData(b"A".to_vec().into()))
        ]
    );
    assert!(run.drain_complete);
    assert_eq!(run.outstanding, 0);
    run.transactions.clear();
    assert_eq!(execute(false), (run, responses));
}

#[test]
fn delayed_withdrawal_keeps_the_port_until_cleanup_across_pauses() {
    let execute = |step| {
        let mut source = Probe {
            actions: vec![
                read(0, 1, 0, 1),
                read(0, 2, 0, 1),
                SourceAction::WithdrawAt { id: 2, at: Tick(8) },
                read(1, 3, 0, 1),
            ],
            ..Probe::default()
        };
        let mut system = System::new(vec![0]).unwrap();
        system
            .mount(Route {
                base: 0,
                target: fixed(8, 3, 1),
            })
            .unwrap();
        system.add_source(0, 0, &mut source).unwrap();
        let limits = RunLimits {
            events: step,
            ticks: 100,
        };
        let run = system
            .run_with_pauses(limits, |events, _| {
                assert!(events < 100);
                Ok(Some(RunLimits {
                    events: step,
                    ticks: 100,
                }))
            })
            .unwrap();
        (run, source.admissions)
    };
    let (run, admissions) = execute(100);
    assert_eq!(record(&run, 0, 2).attempts, [0]);
    assert_eq!(record(&run, 0, 2).withdrawn_at, Some(8));
    assert_eq!(record(&run, 0, 3).attempts, [8]);
    assert_eq!(run.stats.retries, 0);
    assert!(run.drain_complete);
    assert_eq!(admissions.len(), 3);
    assert_eq!(execute(1), (run, admissions));
}

struct PendingWithdrawal {
    split: bool,
    write_id: u64,
    withdrawn: Vec<(Tick, u64)>,
}

impl Source for PendingWithdrawal {
    fn request_window(&self) -> std::num::NonZeroUsize {
        std::num::NonZeroUsize::new(2).unwrap()
    }

    fn output(&self, op: &Operation) -> usize {
        if self.split && matches!(op, Operation::Write { .. }) {
            7
        } else {
            0
        }
    }

    fn on_event(&mut self, at: u64, event: SourceEvent) -> Vec<SourceAction> {
        match event {
            SourceEvent::Wake if at == 0 => vec![
                read(0, 1, 0, 1),
                write(1, self.write_id, 0, b"X"),
                SourceAction::WakeAt(5),
            ],
            SourceEvent::Wake => vec![
                SourceAction::WithdrawIfPending { id: 1 },
                SourceAction::WithdrawIfPending { id: self.write_id },
            ],
            SourceEvent::Response(_) => vec![],
        }
    }

    fn on_withdraw(&mut self, at: Tick, id: u64) {
        self.withdrawn.push((at, id));
    }
}

#[test]
fn pending_withdrawal_uses_the_live_send_route_for_this_source() {
    for split in [false, true] {
        let mut source = PendingWithdrawal {
            split,
            write_id: 2,
            withdrawn: vec![],
        };
        let ports = if split { vec![0, 1, 2] } else { vec![0, 1] };
        let mut system = System::new(ports).unwrap();
        system.add_source(0, 0, &mut source).unwrap();
        if split {
            system.bind_output(0, 7, 2).unwrap();
        }
        system
            .add_source(
                1,
                0,
                Probe {
                    actions: vec![read(2, 2, 0, 1)],
                    ..Probe::default()
                },
            )
            .unwrap();
        system
            .mount(Route {
                base: 0,
                target: fixed(8, 10, 1),
            })
            .unwrap();
        let run = system.run(LIMITS).unwrap();
        assert_eq!(run.stats.reads, 2);
        assert_eq!(run.stats.writes, 0);
        assert_eq!(run.outstanding, 0);
        let write = run
            .transactions
            .iter()
            .find(|tx| tx.withdrawn_at.is_some())
            .unwrap();
        assert_eq!(write.request.source, if split { 2 } else { 0 });
        let label = if split { "port/0.7" } else { "port/0.0" };
        assert_eq!(run.transport_totals[label]["withdrawn"], 1);
        assert_eq!(run.transport_totals["port/1.0"]["withdrawn"], 0);
        assert_eq!(write.withdrawn_at, Some(5));
        assert_eq!(source.withdrawn, [(Tick(5), 2)]);
    }
}

#[test]
fn pending_withdrawal_rejects_ambiguous_ids_across_outputs() {
    let mut system = System::new(vec![0, 2]).unwrap();
    system
        .add_source(
            0,
            0,
            PendingWithdrawal {
                split: true,
                write_id: 1,
                withdrawn: vec![],
            },
        )
        .unwrap();
    system.bind_output(0, 7, 2).unwrap();
    system
        .mount(Route {
            base: 0,
            target: fixed(8, 10, 1),
        })
        .unwrap();
    assert!(
        system
            .run(LIMITS)
            .unwrap_err()
            .contains("ambiguous withdrawal")
    );
}

#[test]
fn split_output_inherits_the_declared_request_window() {
    struct Split;
    impl Source for Split {
        fn request_window(&self) -> std::num::NonZeroUsize {
            std::num::NonZeroUsize::new(2).unwrap()
        }
        fn output(&self, _: &Operation) -> usize {
            1
        }
        fn on_event(&mut self, _: u64, event: SourceEvent) -> Vec<SourceAction> {
            match event {
                SourceEvent::Wake => vec![read(0, 0, 0, 1), read(0, 1, 0, 1)],
                _ => vec![],
            }
        }
    }
    let mut system = System::new(vec![0, 1]).unwrap();
    system.add_source(0, 0, Split).unwrap();
    system.bind_output(0, 1, 1).unwrap();
    system
        .mount(Route {
            base: 0,
            target: fixed(8, 10, 1),
        })
        .unwrap();
    let run = system.run(LIMITS).unwrap();
    assert_eq!(run.stats.reads, 2);
    assert_eq!(run.stats.rejected, 1);
    assert_eq!(run.outstanding, 0);
    assert!(run.transactions.iter().all(|tx| tx.request.source == 1));
}

#[test]
fn dependent_ram_reads_follow_response_data_and_service_latency() {
    struct Chase;
    impl Source for Chase {
        fn on_event(&mut self, at: u64, event: SourceEvent) -> Vec<SourceAction> {
            match event {
                SourceEvent::Wake => vec![read(at, 0, 0, 1)],
                SourceEvent::Response(r) if r.id < 2 => {
                    let ResponseResult::ReadData(bytes) = r.result else {
                        panic!("RAM read failed")
                    };
                    vec![read(at, r.id + 1, bytes[0].into(), 1)]
                }
                _ => vec![],
            }
        }
    }
    let mut machine = System::new(vec![0]).unwrap();
    machine
        .mount(Route {
            base: 0,
            target: Target::FixedRam {
                bandwidth: None,
                size_bytes: 8,
                latency: 10,
                capacity: 2,
                issue_interval: gem5rs::clock::Tick(3),
            },
        })
        .unwrap();
    machine.load_ram(0, &[2, 0, 4, 0, 6]).unwrap();
    machine.add_source(0, 0, Chase).unwrap();
    let run = machine.run(LIMITS).unwrap();
    for (i, tx) in run.transactions.iter().enumerate() {
        assert_eq!(
            tx.request.address,
            gem5rs::address::PhysicalAddress(2 * i as u64)
        );
        assert_eq!(tx.accepted_at, Some(10 * i as u64));
        assert_eq!(tx.completed_at, Some(10 * (i as u64 + 1)));
    }
    assert_eq!(run.tick, 30);
}
