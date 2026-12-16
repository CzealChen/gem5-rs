use super::{Scheduled, Traffic};
use crate::address::PhysicalAddress;
use crate::clock::Tick;
use crate::memory::dram::{Config, ControllerSettings};
use crate::memory::{MemoryConfig, Operation, ResponseResult, RunLimits, StopReason, System};
use std::num::NonZeroUsize;

const BASE: u64 = 1 << 48;
const MIB: u64 = 1 << 20;
const TICKS_PER_SECOND: u64 = 1_000_000_000_000;

fn write(at: u64, id: u64, data: Vec<u8>) -> Scheduled {
    Scheduled {
        at,
        id,
        address: BASE,
        operation: Operation::Write { data },
    }
}

fn native_system(ports: Vec<usize>) -> System<'static> {
    let mut system = System::new(ports).unwrap();
    system
        .mount(MemoryConfig::NativeDram {
            config: Config::ddr4_2400_8x8(
                PhysicalAddress(BASE)..PhysicalAddress(BASE + MIB),
                TICKS_PER_SECOND,
            )
            .unwrap(),
            settings: ControllerSettings {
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
            },
        })
        .unwrap();
    system
}

#[test]
fn traffic_finishes_input_after_scheduled_writes() {
    run_writes(native_system(vec![0]));
}

#[test]
fn idle_dma_allows_finite_input_to_drain() {
    let mut system = native_system(vec![0, 1]);

    let dma = crate::devices::dma::MemoryMover::new(crate::devices::dma::Config {
        shared_start: PhysicalAddress(BASE),
        shared_bytes: MIB,
        window: NonZeroUsize::new(1).unwrap(),
    })
    .unwrap();
    system
        .mount(crate::memory::MemoryMount::device(
            PhysicalAddress(4096),
            crate::devices::dma::Register::SPAN,
            crate::memory::FixedTarget::new(&[1], dma.mmio(1, std::num::NonZeroU64::MIN)).unwrap(),
        ))
        .unwrap();
    system.add_source(1, 0, dma.source()).unwrap();
    run_writes(system);
}

fn run_writes(system: System<'static>) {
    let traffic = Traffic {
        operations: vec![write(0, 1, vec![0x11; 64]), write(1, 2, vec![0x22; 128])],
        priority: 0,
    };
    let mut system = system.with_trace(true);
    system.add_source(0, 0, traffic).unwrap();
    let run = system
        .run(RunLimits {
            events: 1_000,
            ticks: 100_000,
        })
        .unwrap();

    assert_eq!(run.stop, StopReason::Idle);
    assert!(run.drain_complete);
    assert!(run.events < 1_000);
    assert_eq!(run.stats.accepted, 2);
    assert!(run.stats.rejected >= 1);
    assert!(run.stats.retries >= 1);
    assert_eq!(run.transactions.len(), 2);
    assert!(
        run.transactions
            .iter()
            .all(|tx| tx.completed_at.is_some() && tx.delivered_at.is_some())
    );
    assert!(run.transactions.iter().any(|tx| !tx.retries.is_empty()));

    let mut acks: Vec<u64> = run
        .transactions
        .iter()
        .filter(|tx| tx.result == Some(ResponseResult::WriteAck))
        .map(|tx| tx.request.id)
        .collect();
    acks.sort_unstable();
    assert_eq!(acks, vec![1, 2]);
}

#[test]
fn empty_traffic_finishes_input_without_work() {
    let mut system = native_system(vec![0]);
    system
        .add_source(
            0,
            0,
            Traffic {
                operations: Vec::new(),
                priority: 0,
            },
        )
        .unwrap();
    let run = system
        .run(RunLimits {
            events: 100,
            ticks: 1_000,
        })
        .unwrap();

    assert_eq!(run.stop, StopReason::Idle);
    assert!(run.drain_complete);
    assert_eq!(run.stats.accepted, 0);
    assert!(run.transactions.is_empty());
}

#[test]
fn traffic_preserves_future_scheduled_write_until_arrival() {
    let future = 10_000_000;
    let traffic = Traffic {
        operations: vec![
            write(0, 1, vec![0x11; 64]),
            write(future, 2, vec![0x22; 64]),
        ],
        priority: 0,
    };
    let mut system = native_system(vec![0]).with_trace(true);
    system.add_source(0, 0, traffic).unwrap();
    let run = system
        .run(RunLimits {
            events: 10_000,
            ticks: 20_000_000,
        })
        .unwrap();

    assert_eq!(run.stop, StopReason::Idle);
    assert!(run.drain_complete);
    assert!(run.tick >= future);
    let future_writes: Vec<_> = run
        .transactions
        .iter()
        .filter(|tx| tx.request.id == 2)
        .collect();
    assert_eq!(future_writes.len(), 1);
    let future_write = future_writes[0];
    assert_eq!(future_write.arrived_at, future);
    assert_eq!(future_write.accepted_at, Some(future));
    assert_eq!(future_write.result, Some(ResponseResult::WriteAck));
    let delivered = future_write
        .delivered_at
        .expect("future write response is delivered");
    assert!(delivered >= future);
    assert!(run.tick >= delivered);
}
