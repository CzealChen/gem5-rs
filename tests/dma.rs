use gem5rs::address::PhysicalAddress;
use gem5rs::clock::Tick;
use gem5rs::devices::dma::{
    ACKNOWLEDGE, Config, Error, MemoryMover, RESET, Register, START, Status,
};
use gem5rs::memory::{
    FixedTarget, Operation, ResponseResult, Route, RunLimits, RunResult, Source, SourceAction,
    SourceEvent, StopReason, System, Target,
};
use std::num::{NonZeroU64, NonZeroUsize};

const MMIO: u64 = 0x1000;
const SRC: u64 = 0x83;
const DST: u64 = 0x204;
const LIMITS: RunLimits = RunLimits {
    events: 100_000,
    ticks: 20_000_000,
};

struct Driver(Vec<SourceAction>);

impl Source for Driver {
    fn request_window(&self) -> NonZeroUsize {
        NonZeroUsize::new(self.0.len()).unwrap()
    }

    fn on_event(&mut self, _: u64, event: SourceEvent) -> Vec<SourceAction> {
        if event == SourceEvent::Wake {
            return std::mem::take(&mut self.0);
        }
        Vec::new()
    }
}

fn send(at: u64, id: u64, address: u64, operation: Operation) -> SourceAction {
    SourceAction::Send {
        at,
        id,
        address: PhysicalAddress(address),
        operation,
    }
}

fn register(at: u64, id: u64, register: Register, value: u64) -> SourceAction {
    send(
        at,
        id,
        MMIO + register as u64,
        Operation::Write {
            data: value.to_le_bytes().to_vec(),
        },
    )
}

fn backends(size: usize, capacity: usize) -> Vec<Target> {
    vec![
        Target::FixedRam {
            size_bytes: size,
            latency: 1000,
            capacity,
            issue_interval: Tick(0),
            bandwidth: None,
        },
        #[cfg(feature = "ramulator")]
        Target::Ramulator {
            size_bytes: size,
            ticks_per_second: 1_000_000_000_000,
            preset: gem5rs::memory::ramulator::RamulatorPreset::Ddr4_2400r1ch,
        },
    ]
}

fn rig(target: Target, shared_bytes: u64, window: usize) -> (MemoryMover, System<'static>) {
    let dma = MemoryMover::new(Config {
        shared_start: PhysicalAddress(0x80),
        shared_bytes,
        window: NonZeroUsize::new(window).unwrap(),
    })
    .unwrap();
    let mut system = System::new(vec![0, 1]).unwrap();
    system.mount(Route { base: 0, target }).unwrap();
    mount_dma(&mut system, &dma, 1, NonZeroU64::MIN);
    (dma, system)
}

fn mount_dma(
    system: &mut System<'static>,
    dma: &MemoryMover,
    capacity: usize,
    latency: NonZeroU64,
) {
    system
        .mount(gem5rs::memory::MemoryMount::device(
            PhysicalAddress(MMIO),
            Register::SPAN,
            FixedTarget::new(&[capacity], dma.mmio(1, latency)).unwrap(),
        ))
        .unwrap();
    system.add_source(1, 0, dma.source()).unwrap();
}

fn program(at: u64, id: u64, from: u64, to: u64, length: u64) -> [SourceAction; 4] {
    [
        register(at, id, Register::Source, from),
        register(at + 1, id + 1, Register::Destination, to),
        register(at + 2, id + 2, Register::Length, length),
        register(at + 3, id + 3, Register::Command, START),
    ]
}

fn read_register(at: u64, id: u64, register: Register) -> SourceAction {
    send(at, id, MMIO + register as u64, Operation::Read { size: 8 })
}

fn register_value(run: &RunResult, id: u64) -> u64 {
    let response = &run
        .transactions
        .iter()
        .find(|tx| tx.request.source == 0 && tx.request.id == id)
        .unwrap()
        .result;
    let Some(ResponseResult::ReadData(bytes)) = response else {
        panic!("missing MMIO read")
    };
    u64::from_le_bytes(bytes.as_slice().try_into().unwrap())
}

#[test]
fn mmio_copy_uses_memory_transactions_and_preserves_guard_bytes() {
    for target in backends(MMIO as usize, 1) {
        let (dma, mut system) = rig(target, 0x400, 40);
        let data: Vec<_> = (1..=139).collect();
        system.load_ram(SRC, &data).unwrap();
        system.load_ram(DST - 1, &[0xB4; 141]).unwrap();
        system
            .add_source(
                0,
                0,
                Driver(vec![
                    register(0, 0, Register::Source, SRC),
                    register(1, 1, Register::Destination, DST),
                    register(2, 2, Register::Length, data.len() as u64),
                    register(3, 3, Register::Command, START),
                    send(
                        5_000_000,
                        4,
                        MMIO + Register::Status as u64,
                        Operation::Read { size: 8 },
                    ),
                    send(5_000_001, 5, DST - 1, Operation::Read { size: 1 }),
                    send(
                        5_000_002,
                        6,
                        DST + data.len() as u64,
                        Operation::Read { size: 1 },
                    ),
                ]),
            )
            .unwrap();
        let run = system.run(LIMITS).unwrap();
        assert_eq!(run.stop, StopReason::Idle);
        assert!(run.drain_complete);
        assert!(dma.interrupt_pending());
        assert_eq!(dma.status(), Status::Done);
        assert!(
            dma.completed_ranges()
                .into_iter()
                .eq(std::iter::once(0..139))
        );
        assert!(
            run.transactions
                .iter()
                .any(|tx| tx.request.source == 1 && !tx.retries.is_empty())
        );
        let mut writes: Vec<_> = run
            .transactions
            .iter()
            .filter_map(|tx| match &tx.request.operation {
                Operation::Write { data } if tx.request.source == 1 => {
                    assert_eq!(tx.result, Some(ResponseResult::WriteAck));
                    Some((tx.request.address.0, data.as_slice()))
                }
                _ => None,
            })
            .collect();
        writes.sort_unstable_by_key(|(addr, _)| *addr);
        assert_eq!(
            writes
                .iter()
                .flat_map(|(_, bytes)| bytes.iter().copied())
                .collect::<Vec<_>>(),
            data
        );
        for id in [5, 6] {
            assert!(run.transactions.iter().any(|tx| tx.request.source == 0
                && tx.request.id == id
                && tx.result == Some(ResponseResult::ReadData(vec![0xB4].into()))));
        }
    }
}

#[test]
fn reset_with_a_write_in_flight_reports_only_committed_ranges() {
    for target in backends(0x800, 8) {
        let run_copy = |reset_at: Option<u64>| {
            let (dma, mut system) = rig(target, 0x700, 8);
            system.load_ram(0x80, &[0x6c; 128]).unwrap();
            let mut actions = program(0, 0, 0x80, 0x400, 128).to_vec();
            if let Some(at) = reset_at {
                actions.push(register(at, 4, Register::Command, RESET));
                actions.push(read_register(at + 2, 5, Register::Status));
                actions.push(read_register(10_000_000, 6, Register::Status));
                actions.push(register(10_000_001, 7, Register::Command, ACKNOWLEDGE));
            }
            system.add_source(0, 0, Driver(actions)).unwrap();
            (dma, system.run(LIMITS).unwrap())
        };
        let (_, baseline) = run_copy(None);
        let first_write = baseline
            .transactions
            .iter()
            .find(|tx| {
                tx.request.source == 1 && matches!(tx.request.operation, Operation::Write { .. })
            })
            .unwrap();
        let reset_at = first_write.accepted_at.unwrap() + 1;
        assert!(reset_at + 4 < first_write.completed_at.unwrap());

        let (dma, stopped) = run_copy(Some(reset_at));
        assert!(stopped.drain_complete);
        assert_eq!(register_value(&stopped, 5), Status::Busy as u64);
        assert_eq!(register_value(&stopped, 6), Status::Reset as u64);
        assert!(!dma.interrupt_pending());
        let completed: std::collections::BTreeSet<_> = stopped
            .transactions
            .iter()
            .filter_map(|tx| {
                if tx.request.source == 1
                    && tx.result == Some(ResponseResult::WriteAck)
                    && let Operation::Write { data } = &tx.request.operation
                {
                    let offset = tx.request.address.0 - 0x400;
                    return Some(offset..offset + data.len() as u64);
                }
                None
            })
            .flatten()
            .collect();
        let published = dma.completed_ranges().into_iter().flatten().collect();
        assert_eq!(completed, published);
        assert!(!completed.is_empty() && completed.len() < 128);
    }
}

#[test]
fn reset_withdraws_waiting_requests_and_allows_a_new_command() {
    for target in backends(0x800, 1) {
        let (dma, mut system) = rig(target, 0x700, 40);
        system.load_ram(0x80, &[0xA5; 512]).unwrap();
        let mut actions = program(0, 0, 0x80, 0x400, 512).to_vec();
        actions.push(register(5, 4, Register::Command, RESET));
        actions.push(read_register(5_000_000, 5, Register::Status));
        actions.extend(program(5_000_010, 6, 0x80, 0x400, 8));
        system.add_source(0, 0, Driver(actions)).unwrap();
        let run = system.run(LIMITS).unwrap();
        assert!(run.drain_complete);
        assert!(
            run.transactions
                .iter()
                .any(|tx| tx.request.source == 1 && tx.withdrawn_at.is_some())
        );
        assert_eq!(register_value(&run, 5), Status::Reset as u64);
        assert_eq!(dma.status(), Status::Done);
        assert!(dma.completed_ranges().into_iter().eq(std::iter::once(0..8)));
        assert_eq!(
            run.transactions
                .iter()
                .filter(|tx| tx.request.source == 1 && tx.result == Some(ResponseResult::WriteAck))
                .count(),
            1
        );
    }
}

#[test]
fn a_fault_after_the_first_write_preserves_the_prefix_and_reports_failure() {
    for target in backends(0x800, 1) {
        let (dma, mut system) = rig(target, 0x810, 1);
        system.load_ram(0x80, &[0x19; 16]).unwrap();
        system
            .add_source(
                0,
                0,
                Driver(
                    program(0, 0, 0x80, 0x7f8, 16)
                        .into_iter()
                        .chain([
                            read_register(4_000_000, 5, Register::Status),
                            read_register(4_000_001, 6, Register::Error),
                            read_register(4_000_002, 7, Register::RangeLength),
                        ])
                        .collect(),
                ),
            )
            .unwrap();
        let run = system.run(LIMITS).unwrap();
        assert!(run.drain_complete);
        assert_eq!(dma.status(), Status::Error);
        assert!(dma.interrupt_pending());
        assert!(dma.completed_ranges().into_iter().eq(std::iter::once(0..8)));
        assert_eq!(register_value(&run, 5), Status::Error as u64);
        assert_eq!(register_value(&run, 6), Error::Transaction as u64);
        assert_eq!(register_value(&run, 7), 8);
    }
}

#[test]
fn window_bounds_requests_and_aggregates_out_of_order_responses() {
    for fast in backends(0x770, 4) {
        let mut ticks = Vec::new();
        for window in [1, 4] {
            let dma = MemoryMover::new(Config {
                shared_start: PhysicalAddress(0x80),
                shared_bytes: 0x700,
                window: NonZeroUsize::new(window).unwrap(),
            })
            .unwrap();
            let mut system = System::new(vec![0, 1]).unwrap();
            system
                .mount(Route {
                    base: 0,
                    target: Target::FixedRam {
                        size_bytes: 0x90,
                        latency: 1_000_000,
                        capacity: 2,
                        issue_interval: Tick(0),
                        bandwidth: None,
                    },
                })
                .unwrap();
            system
                .mount(Route {
                    base: 0x90,
                    target: fast,
                })
                .unwrap();
            mount_dma(&mut system, &dma, 1, NonZeroU64::MIN);
            system.load_ram(0x80, &[0x73; 16]).unwrap();
            system.load_ram(0x90, &[0x59; 48]).unwrap();
            system
                .add_source(0, 0, Driver(program(0, 0, 0x80, 0x400, 64).into()))
                .unwrap();
            let run = system.run(LIMITS).unwrap();
            assert!(run.drain_complete);
            assert_eq!(dma.status(), Status::Done);
            assert!(
                dma.completed_ranges()
                    .into_iter()
                    .eq(std::iter::once(0..64))
            );
            let mut reads: Vec<_> = run
                .transactions
                .iter()
                .filter(|tx| {
                    tx.request.source == 1 && matches!(tx.request.operation, Operation::Read { .. })
                })
                .collect();
            reads.sort_by_key(|tx| tx.delivery_order);
            if window == 4 {
                assert!(reads[0].request.address.0 >= 0x90);
            } else {
                assert_eq!(reads[0].request.address.0, 0x80);
            }
            assert_eq!(reads.len(), 8);
            ticks.push(run.tick);
        }
        assert!(ticks[1] < ticks[0]);
    }
}

#[test]
fn board_exit_cancels_unaccepted_requests_and_drains_accepted_work() {
    for target in backends(0x800, 1) {
        let (dma, mut system) = rig(target, 0x700, 40);
        system
            .mount(Route {
                base: 0x900,
                target: Target::ExitMmio {
                    width: 1,
                    latency: 1,
                },
            })
            .unwrap();
        system
            .add_source(
                0,
                0,
                Driver(
                    program(0, 0, 0x80, 0x400, 512)
                        .into_iter()
                        .chain([send(8, 4, 0x900, Operation::Write { data: vec![0] })])
                        .collect(),
                ),
            )
            .unwrap();
        let run = system.run(LIMITS).unwrap();
        assert_eq!(run.stop, StopReason::Exit(0));
        assert!(run.drain_complete);
        assert_eq!(dma.status(), Status::Error);
        assert!(dma.completed_ranges().is_empty());
        assert!(
            run.transactions
                .iter()
                .any(|tx| tx.request.source == 1 && tx.withdrawn_at.is_some())
        );
        assert!(run.transactions.iter().any(|tx| tx.request.source == 1
            && tx.delivered_at.is_some_and(|at| at > run.measurement_end)));
    }
}

#[test]
fn start_completing_after_board_exit_reports_stopped_without_issuing_dma() {
    for target in backends(0x800, 1) {
        let dma = MemoryMover::new(Config {
            shared_start: PhysicalAddress(0x80),
            shared_bytes: 0x700,
            window: NonZeroUsize::MIN,
        })
        .unwrap();
        let mut system = System::new(vec![0, 1]).unwrap();
        system.mount(Route { base: 0, target }).unwrap();
        mount_dma(&mut system, &dma, 2, NonZeroU64::new(100).unwrap());
        system
            .mount(Route {
                base: 0x900,
                target: Target::ExitMmio {
                    width: 1,
                    latency: 1,
                },
            })
            .unwrap();
        system
            .add_source(
                0,
                0,
                Driver(vec![
                    register(0, 0, Register::Source, SRC),
                    register(110, 1, Register::Destination, DST),
                    register(220, 2, Register::Length, 8),
                    register(330, 3, Register::Command, START),
                    read_register(331, 4, Register::Error),
                    send(340, 5, 0x900, Operation::Write { data: vec![0] }),
                ]),
            )
            .unwrap();
        let run = system.run(LIMITS).unwrap();
        assert_eq!(run.stop, StopReason::Exit(0));
        assert_eq!(run.measurement_end, 341);
        let start = run
            .transactions
            .iter()
            .find(|tx| tx.request.id == 3)
            .unwrap();
        assert_eq!(start.accepted_at, Some(330));
        assert_eq!(start.delivered_at, Some(430));
        assert_eq!(start.result, Some(ResponseResult::WriteAck));
        assert_eq!(dma.status(), Status::Error);
        assert_eq!(register_value(&run, 4), Error::Stopped as u64);
        assert!(dma.interrupt_pending());
        assert!(dma.completed_ranges().is_empty());
        assert!(run.transactions.iter().all(|tx| tx.request.source == 0));
        assert_eq!(run.tick, 431);
        assert_eq!(run.outstanding, 0);
        assert!(run.drain_complete);
    }
}

#[test]
fn invalid_commands_do_not_issue_any_memory_requests() {
    for target in backends(0x800, 1) {
        let (_, mut system) = rig(target, 0x700, 4);
        let mut actions = Vec::new();
        for (index, (from, to, length)) in [
            (0x80, 0x400, 0),
            (0x80, 0x88, 16),
            (u64::MAX - 7, 0x400, 16),
            (0x80, MMIO, 16),
        ]
        .into_iter()
        .enumerate()
        {
            let at = index as u64 * 10;
            actions.extend(program(at, at, from, to, length));
            actions.push(read_register(at + 5, at + 5, Register::Error));
        }
        system.add_source(0, 0, Driver(actions)).unwrap();
        let run = system.run(LIMITS).unwrap();
        assert!(run.drain_complete);
        assert!(run.transactions.iter().all(|tx| tx.request.source == 0));
        for (id, error) in [
            (5, Error::ZeroLength),
            (15, Error::Overlap),
            (25, Error::OutsideShared),
            (35, Error::OutsideShared),
        ] {
            assert_eq!(register_value(&run, id), error as u64);
        }
    }
}

#[test]
fn checkpoint_restores_the_dma_interrupt_on_the_bound_line_until_acknowledged() {
    use gem5rs::memory::{FixedDevice, Request};
    let config = Config {
        shared_start: PhysicalAddress(0x80),
        shared_bytes: 512,
        window: NonZeroUsize::MIN,
    };
    let original = MemoryMover::new(config).unwrap();
    let mut mmio = original.mmio(1, NonZeroU64::MIN);
    let command = |value: u64| Request {
        source: 0,
        initiator: None,
        id: 0,
        address: PhysicalAddress(MMIO + Register::Command as u64),
        operation: Operation::Write {
            data: value.to_le_bytes().to_vec(),
        },
        priority: 0,
    };
    mmio.complete(Tick(1), Register::Command as usize, &command(START));
    assert_eq!(original.status(), Status::Error);
    assert!(original.interrupt_pending());
    let saved = serde_json::to_vec(&mmio.save_device().unwrap()).unwrap();
    let restored = MemoryMover::new(config).unwrap();
    let mut target = restored.mmio(1, NonZeroU64::MIN);
    target
        .restore_device(serde_json::from_slice(&saved).unwrap())
        .unwrap();
    assert_eq!(restored.status(), Status::Error);
    assert!(restored.interrupt_pending());
    target.complete(Tick(2), Register::Command as usize, &command(ACKNOWLEDGE));
    assert!(!restored.interrupt_pending());
    assert!(original.interrupt_pending());
}
