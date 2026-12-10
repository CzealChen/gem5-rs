use gem5rs::address::PhysicalAddress;
use gem5rs::clock::Tick;
use gem5rs::memory::dram::{Config, ControllerSettings};
use gem5rs::memory::{
    AtomicKind, AtomicWidth, Fault, FixedDevice, FixedTarget, MemoryConfig, MemoryMount, Operation,
    Request, ResponseResult, RunLimits, Source, SourceAction, SourceEvent, StopReason, System,
    TargetCompletion,
};
use std::num::{NonZeroU64, NonZeroUsize};

const BASE: u64 = 1 << 48;
const MIB: u64 = 1 << 20;
const TICKS_PER_SECOND: u64 = 1_000_000_000_000;

fn config() -> Config {
    Config::ddr4_2400_8x8(
        PhysicalAddress(BASE)..PhysicalAddress(BASE + MIB),
        TICKS_PER_SECOND,
    )
    .unwrap()
}

fn settings() -> ControllerSettings {
    ControllerSettings {
        read_buffer: NonZeroUsize::new(4).unwrap(),
        write_buffer: NonZeroUsize::new(4).unwrap(),
        write_low_threshold: NonZeroUsize::new(2).unwrap(),
        write_high_threshold: NonZeroUsize::new(3).unwrap(),
        min_reads_per_switch: 1,
        min_writes_per_switch: 2,
        max_parent_requests: NonZeroUsize::new(4).unwrap(),
        frontend_latency: Tick(10_000),
        backend_latency: Tick(10_000),
    }
}

#[derive(Default)]
struct ScriptSource {
    actions: Vec<SourceAction>,
    received: Vec<(u64, u64, ResponseResult)>,
    finished: bool,
}

impl Source for ScriptSource {
    fn request_window(&self) -> NonZeroUsize {
        NonZeroUsize::new(self.actions.len().max(1)).unwrap()
    }

    fn on_event(&mut self, at: u64, event: SourceEvent) -> Vec<SourceAction> {
        match event {
            SourceEvent::Wake => {
                let mut actions = std::mem::take(&mut self.actions);
                if !self.finished {
                    self.finished = true;
                    actions.push(SourceAction::FinishInput);
                }
                actions
            }
            SourceEvent::Response(response) => {
                self.received.push((at, response.id, response.result));
                Vec::new()
            }
        }
    }
}

#[test]
fn native_system_cold_read_at_high_base_completes_once() {
    let mut source = ScriptSource {
        actions: vec![SourceAction::Send {
            at: 0,
            id: 1,
            address: PhysicalAddress(BASE),
            operation: Operation::Read { size: 8 },
        }],
        ..ScriptSource::default()
    };
    let mut system = System::new(vec![0]).unwrap();
    system
        .mount(MemoryConfig::NativeDram {
            config: config(),
            settings: settings(),
        })
        .unwrap();
    system.load_ram(BASE, &[0xab; 8]).unwrap();
    system.add_source(0, 0, &mut source).unwrap();
    let run = system
        .run(RunLimits {
            events: 10_000,
            ticks: 1_000_000_000_000,
        })
        .unwrap();

    assert_eq!(run.stop, StopReason::Idle);
    assert!(run.drain_complete);
    assert_eq!(
        source.received,
        vec![(65_812, 1, ResponseResult::ReadData(vec![0xab; 8].into()))]
    );
    assert_eq!(run.stats.accepted, 1);
    assert_eq!(run.stats.rejected, 0);
}

#[test]
fn native_system_adjacent_apertures_convert_exclusive_ends_correctly() {
    let last_first = BASE + MIB - 1;
    let first_second = BASE + MIB;
    let mut source = ScriptSource {
        actions: vec![
            SourceAction::Send {
                at: 0,
                id: 1,
                address: PhysicalAddress(last_first),
                operation: Operation::Read { size: 1 },
            },
            SourceAction::Send {
                at: 0,
                id: 2,
                address: PhysicalAddress(first_second),
                operation: Operation::Read { size: 1 },
            },
            SourceAction::Send {
                at: 0,
                id: 3,
                address: PhysicalAddress(first_second - 4),
                operation: Operation::Read { size: 8 },
            },
            SourceAction::Send {
                at: 0,
                id: 4,
                address: PhysicalAddress(BASE + 2 * MIB + 8),
                operation: Operation::Read { size: 1 },
            },
        ],
        ..ScriptSource::default()
    };
    let second = Config::ddr4_2400_8x8(
        PhysicalAddress(BASE + MIB)..PhysicalAddress(BASE + 2 * MIB),
        TICKS_PER_SECOND,
    )
    .unwrap();
    let mut system = System::new(vec![0]).unwrap();
    system
        .mount(MemoryConfig::NativeDram {
            config: config(),
            settings: settings(),
        })
        .unwrap();
    system
        .mount(MemoryConfig::NativeDram {
            config: second,
            settings: settings(),
        })
        .unwrap();
    system.load_ram(last_first, &[0xaa]).unwrap();
    system.load_ram(first_second, &[0xbb]).unwrap();
    system.add_source(0, 0, &mut source).unwrap();
    let run = system
        .run(RunLimits {
            events: 10_000,
            ticks: 1_000_000_000_000,
        })
        .unwrap();

    assert_eq!(run.stop, StopReason::Idle);
    assert!(run.drain_complete);
    let mut received: Vec<_> = source
        .received
        .iter()
        .map(|(_, id, result)| (*id, result.clone()))
        .collect();
    received.sort_by_key(|(id, _)| *id);
    assert_eq!(
        received,
        vec![
            (1, ResponseResult::ReadData(vec![0xaa].into())),
            (2, ResponseResult::ReadData(vec![0xbb].into())),
            (3, ResponseResult::Fault(Fault::CrossesRoute)),
            (4, ResponseResult::Fault(Fault::Unmapped)),
        ]
    );
}

#[test]
fn native_system_write_ack_precedes_physical_drain_without_duplicates() {
    let mut source = ScriptSource {
        actions: vec![
            SourceAction::Send {
                at: 0,
                id: 1,
                address: PhysicalAddress(BASE),
                operation: Operation::Write {
                    data: vec![0x22; 8],
                },
            },
            SourceAction::Send {
                at: 0,
                id: 2,
                address: PhysicalAddress(BASE),
                operation: Operation::Read { size: 8 },
            },
        ],
        ..ScriptSource::default()
    };
    let mut system = System::new(vec![0]).unwrap();
    system
        .mount(MemoryConfig::NativeDram {
            config: config(),
            settings: settings(),
        })
        .unwrap();
    system.add_source(0, 0, &mut source).unwrap();
    let run = system
        .run(RunLimits {
            events: 10_000,
            ticks: 1_000_000_000_000,
        })
        .unwrap();

    assert_eq!(run.stop, StopReason::Idle);
    assert!(run.drain_complete);
    assert_eq!(run.tick, 45_812);
    assert_eq!(
        source.received,
        vec![
            (10_000, 1, ResponseResult::WriteAck),
            (10_000, 2, ResponseResult::ReadData(vec![0x22; 8].into())),
        ]
    );
    assert_eq!(run.stats.accepted, 2);
}

#[test]
fn native_system_retries_rejected_write_and_drains_finite_input_once() {
    let mut source = ScriptSource {
        actions: vec![
            SourceAction::Send {
                at: 0,
                id: 1,
                address: PhysicalAddress(BASE),
                operation: Operation::Write {
                    data: vec![0x11; 64],
                },
            },
            SourceAction::Send {
                at: 1,
                id: 2,
                address: PhysicalAddress(BASE),
                operation: Operation::Write {
                    data: vec![0x22; 128],
                },
            },
        ],
        ..ScriptSource::default()
    };
    let mut system = System::new(vec![0]).unwrap();
    system
        .mount(MemoryConfig::NativeDram {
            config: config(),
            settings: ControllerSettings {
                read_buffer: NonZeroUsize::new(2).unwrap(),
                write_buffer: NonZeroUsize::new(2).unwrap(),
                write_low_threshold: NonZeroUsize::new(1).unwrap(),
                write_high_threshold: NonZeroUsize::new(1).unwrap(),
                min_reads_per_switch: 1,
                min_writes_per_switch: 1,
                max_parent_requests: NonZeroUsize::new(8).unwrap(),
                frontend_latency: Tick(10_000),
                backend_latency: Tick(10_000),
            },
        })
        .unwrap();
    system.add_source(0, 0, &mut source).unwrap();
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
    for id in [1, 2] {
        assert_eq!(
            source
                .received
                .iter()
                .filter(
                    |(_, received, result)| *received == id && *result == ResponseResult::WriteAck
                )
                .count(),
            1
        );
    }
}

#[test]
fn native_system_failed_mount_rollback_allows_retry_on_same_region() {
    let mut source = ScriptSource {
        actions: vec![
            SourceAction::Send {
                at: 0,
                id: 1,
                address: PhysicalAddress(BASE),
                operation: Operation::Read { size: 8 },
            },
            SourceAction::Send {
                at: 0,
                id: 2,
                address: PhysicalAddress(BASE + 2 * MIB),
                operation: Operation::Read { size: 8 },
            },
        ],
        ..ScriptSource::default()
    };
    let mut system = System::new(vec![0]).unwrap();
    system
        .mount(MemoryConfig::NativeDram {
            config: config(),
            settings: settings(),
        })
        .unwrap();

    let overlap = system.mount(MemoryConfig::NativeDram {
        config: config(),
        settings: settings(),
    });
    assert!(overlap.is_err(), "overlapping native aperture must fail");

    let other = Config::ddr4_2400_8x8(
        PhysicalAddress(BASE + 2 * MIB)..PhysicalAddress(BASE + 3 * MIB),
        TICKS_PER_SECOND,
    )
    .unwrap();
    let failed = system.mount(MemoryConfig::NativeDram {
        config: other.clone(),
        settings: ControllerSettings {
            write_low_threshold: NonZeroUsize::new(2).unwrap(),
            write_buffer: NonZeroUsize::new(2).unwrap(),
            ..settings()
        },
    });
    assert!(failed.is_err(), "invalid controller settings must fail");
    assert!(
        system.load_ram(BASE + 2 * MIB, &[0x6b; 8]).is_err(),
        "failed mount must not leave a route"
    );

    system
        .mount(MemoryConfig::NativeDram {
            config: other,
            settings: settings(),
        })
        .unwrap();
    system.load_ram(BASE, &[0x5a; 8]).unwrap();
    system.load_ram(BASE + 2 * MIB, &[0x6b; 8]).unwrap();
    system.add_source(0, 0, &mut source).unwrap();
    let run = system
        .run(RunLimits {
            events: 10_000,
            ticks: 1_000_000_000_000,
        })
        .unwrap();

    assert_eq!(run.stop, StopReason::Idle);
    assert!(run.drain_complete);
    let mut received: Vec<_> = source
        .received
        .iter()
        .map(|(_, id, result)| (*id, result.clone()))
        .collect();
    received.sort_by_key(|(id, _)| *id);
    assert_eq!(
        received,
        vec![
            (1, ResponseResult::ReadData(vec![0x5a; 8].into())),
            (2, ResponseResult::ReadData(vec![0x6b; 8].into())),
        ]
    );
}

struct DeviceRam;

impl FixedDevice for DeviceRam {
    fn select_lane(&self, _offset: usize, _request: &Request) -> Result<usize, Fault> {
        Ok(0)
    }

    fn service_latency(&self, _at: Tick, _offset: usize, _request: &Request) -> NonZeroU64 {
        NonZeroU64::new(1).unwrap()
    }

    fn complete(&mut self, _at: Tick, _offset: usize, _request: &Request) -> TargetCompletion {
        TargetCompletion::Respond(ResponseResult::WriteAck)
    }
}

#[test]
fn native_system_accepts_atomics_while_generic_devices_refuse_them() {
    let mut atomic_source = ScriptSource {
        actions: vec![SourceAction::Send {
            at: 0,
            id: 1,
            address: PhysicalAddress(BASE),
            operation: Operation::Atomic {
                kind: AtomicKind::Add,
                width: AtomicWidth::Double,
                operand: 3,
            },
        }],
        ..ScriptSource::default()
    };
    let mut native = System::new(vec![0]).unwrap();
    native
        .mount(MemoryConfig::NativeDram {
            config: config(),
            settings: settings(),
        })
        .unwrap();
    native.load_ram(BASE, &5u64.to_le_bytes()).unwrap();
    native.add_source(0, 0, &mut atomic_source).unwrap();
    let run = native
        .run(RunLimits {
            events: 10_000,
            ticks: 1_000_000_000_000,
        })
        .unwrap();

    assert_eq!(run.stop, StopReason::Idle);
    assert!(run.drain_complete);
    assert_eq!(
        atomic_source.received,
        vec![(
            10_000,
            1,
            ResponseResult::ReadData(5u64.to_le_bytes().to_vec().into())
        )]
    );

    let mut device_source = ScriptSource {
        actions: vec![SourceAction::Send {
            at: 0,
            id: 1,
            address: PhysicalAddress(0x1000),
            operation: Operation::Atomic {
                kind: AtomicKind::Add,
                width: AtomicWidth::Double,
                operand: 1,
            },
        }],
        ..ScriptSource::default()
    };
    let mut device = System::new(vec![0]).unwrap();
    device
        .mount(MemoryMount::device(
            gem5rs::address::PhysicalAddress(0x1000),
            8,
            FixedTarget::new(&[1], DeviceRam).unwrap(),
        ))
        .unwrap();
    device.add_source(0, 0, &mut device_source).unwrap();
    let run = device
        .run(RunLimits {
            events: 100,
            ticks: 100,
        })
        .unwrap();

    assert_eq!(run.stop, StopReason::Idle);
    assert_eq!(
        device_source.received,
        vec![(1, 1, ResponseResult::Fault(Fault::InvalidMmioAccess))]
    );
}
