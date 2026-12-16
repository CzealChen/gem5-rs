use gem5rs::address::PhysicalAddress;
use gem5rs::clock::Tick;
use gem5rs::memory::dram::{Config, ControllerSettings};
use gem5rs::memory::{
    AtomicKind, AtomicWidth, Fault, FixedDevice, FixedTarget, MemoryConfig, MemoryMount, Operation,
    Request, ResponseResult, RunLimits, Source, SourceAction, SourceEvent, StopReason, System,
    TargetCompletion,
};
use std::collections::{BTreeMap, BTreeSet};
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
        scheduler: Default::default(),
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
                scheduler: Default::default(),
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

const SECOND_BASE: u64 = BASE + 0x80000;
const LATER_TICK: u64 = 12_000_000;

struct CausalSource {
    initial: Vec<SourceAction>,
    read_after_write: BTreeMap<u64, (u64, PhysicalAddress, usize)>,
    outstanding: BTreeSet<u64>,
    received: Vec<(u64, ResponseResult)>,
    finished: bool,
}

impl Source for CausalSource {
    fn request_window(&self) -> NonZeroUsize {
        NonZeroUsize::new(16).unwrap()
    }

    fn on_event(&mut self, at: u64, event: SourceEvent) -> Vec<SourceAction> {
        match event {
            SourceEvent::Wake => {
                let actions = std::mem::take(&mut self.initial);
                for action in &actions {
                    if let SourceAction::Send { id, .. } = action {
                        self.outstanding.insert(*id);
                    }
                }
                actions
            }
            SourceEvent::Response(response) => {
                assert!(
                    self.outstanding.remove(&response.id),
                    "response for unknown request {}",
                    response.id
                );
                let mut actions = Vec::new();
                if let Some((read_id, address, size)) =
                    self.read_after_write.get(&response.id).copied()
                {
                    assert!(
                        matches!(response.result, ResponseResult::WriteAck),
                        "read-after-write dependency {} needs a WriteAck",
                        response.id
                    );
                    self.outstanding.insert(read_id);
                    actions.push(SourceAction::Send {
                        at,
                        id: read_id,
                        address,
                        operation: Operation::Read { size },
                    });
                }
                self.received.push((response.id, response.result));
                if self.outstanding.is_empty() && !self.finished {
                    self.finished = true;
                    actions.push(SourceAction::FinishInput);
                }
                actions
            }
        }
    }
}

fn causal_source(base: u64, salt: u8) -> (CausalSource, BTreeMap<u64, ResponseResult>) {
    let start = 7_760_000u64;
    let preloaded = base + 0x10000;
    let first = base;
    let second = base + 128;
    let third = base + 256;
    let crossburst = base + 8192 + 60;
    let late = base + 0x4000;

    let preloaded_bytes = vec![0x50 + salt; 64];
    let first_bytes = vec![0x10 + salt; 64];
    let second_bytes = vec![0x20 + salt; 64];
    let third_bytes = vec![0x30 + salt; 64];
    let crossburst_bytes = vec![0xd0 + salt; 8];
    let late_bytes = vec![0x60 + salt; 64];

    let initial = vec![
        SourceAction::Send {
            at: start,
            id: 1,
            address: PhysicalAddress(preloaded),
            operation: Operation::Read { size: 64 },
        },
        SourceAction::Send {
            at: start,
            id: 2,
            address: PhysicalAddress(first),
            operation: Operation::Write {
                data: first_bytes.clone(),
            },
        },
        SourceAction::Send {
            at: start,
            id: 3,
            address: PhysicalAddress(second),
            operation: Operation::Write {
                data: second_bytes.clone(),
            },
        },
        SourceAction::Send {
            at: start,
            id: 4,
            address: PhysicalAddress(third),
            operation: Operation::Write {
                data: third_bytes.clone(),
            },
        },
        SourceAction::Send {
            at: start,
            id: 5,
            address: PhysicalAddress(crossburst),
            operation: Operation::Write {
                data: crossburst_bytes.clone(),
            },
        },
        SourceAction::Send {
            at: LATER_TICK,
            id: 10,
            address: PhysicalAddress(late),
            operation: Operation::Write {
                data: late_bytes.clone(),
            },
        },
    ];

    let mut read_after_write = BTreeMap::new();
    read_after_write.insert(2, (6u64, PhysicalAddress(first), 64usize));
    read_after_write.insert(3, (7, PhysicalAddress(second), 64));
    read_after_write.insert(4, (8, PhysicalAddress(third), 64));
    read_after_write.insert(5, (9, PhysicalAddress(crossburst), 8));
    read_after_write.insert(10, (11, PhysicalAddress(late), 64));

    let mut expected = BTreeMap::new();
    expected.insert(1u64, ResponseResult::ReadData(preloaded_bytes.into()));
    expected.insert(2, ResponseResult::WriteAck);
    expected.insert(3, ResponseResult::WriteAck);
    expected.insert(4, ResponseResult::WriteAck);
    expected.insert(5, ResponseResult::WriteAck);
    expected.insert(6, ResponseResult::ReadData(first_bytes.into()));
    expected.insert(7, ResponseResult::ReadData(second_bytes.into()));
    expected.insert(8, ResponseResult::ReadData(third_bytes.into()));
    expected.insert(9, ResponseResult::ReadData(crossburst_bytes.into()));
    expected.insert(10, ResponseResult::WriteAck);
    expected.insert(11, ResponseResult::ReadData(late_bytes.into()));

    (
        CausalSource {
            initial,
            read_after_write,
            outstanding: BTreeSet::new(),
            received: Vec::new(),
            finished: false,
        },
        expected,
    )
}

fn assert_source(received: &[(u64, ResponseResult)], expected: &BTreeMap<u64, ResponseResult>) {
    let mut actual = BTreeMap::new();
    for (id, result) in received {
        assert!(
            actual.insert(*id, result.clone()).is_none(),
            "response {} delivered more than once",
            id
        );
    }
    assert_eq!(&actual, expected);
}

#[test]
fn native_system_two_sources_cross_refresh_with_causal_reads_and_retries() {
    let (mut first, expected_first) = causal_source(BASE, 0);
    let (mut second, expected_second) = causal_source(SECOND_BASE, 1);

    let mut system = System::new(vec![0, 1]).unwrap();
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
                ..settings()
            },
        })
        .unwrap();
    system.load_ram(BASE + 0x10000, &[0x50; 64]).unwrap();
    system.load_ram(SECOND_BASE + 0x10000, &[0x51; 64]).unwrap();
    system.add_source(0, 0, &mut first).unwrap();
    system.add_source(1, 0, &mut second).unwrap();

    let run = system
        .run(RunLimits {
            events: 200_000,
            ticks: 1_000_000_000_000,
        })
        .unwrap();

    assert_eq!(run.stop, StopReason::Idle);
    assert!(run.drain_complete);
    assert!(
        run.events < 200_000,
        "run must stay within the event budget"
    );
    assert!(
        run.stats.rejected > 0,
        "small buffers must reject some input"
    );
    assert!(run.stats.retries > 0, "rejected input must be retried");
    assert_eq!(
        run.stats.accepted, 22,
        "each of the 22 requests is accepted once"
    );
    assert_eq!(run.stats.reads, 12);
    assert_eq!(run.stats.writes, 10);

    assert_source(&first.received, &expected_first);
    assert_source(&second.received, &expected_second);

    assert!(
        run.transactions.iter().all(|tx| tx.withdrawn_at.is_none()),
        "no request may be withdrawn"
    );
    assert!(
        run.transactions.iter().all(|tx| tx.accepted_at.is_some()
            && tx.completed_at.is_some()
            && tx.delivered_at.is_some()),
        "accepted requests must all complete and deliver"
    );
    assert_eq!(
        run.transactions
            .iter()
            .filter(|tx| tx.completed_at.is_some())
            .count(),
        run.stats.accepted as usize,
        "accepted and completed counts must agree"
    );
    assert!(
        run.transactions.iter().any(|tx| !tx.retries.is_empty()),
        "at least one transaction must record a retry"
    );

    for (source, probe) in [(0usize, &first), (1, &second)] {
        for (&write_id, &(read_id, _, _)) in &probe.read_after_write {
            let write = run
                .transactions
                .iter()
                .find(|tx| tx.request.source == source && tx.request.id == write_id)
                .expect("write transaction exists");
            let read = run
                .transactions
                .iter()
                .find(|tx| tx.request.source == source && tx.request.id == read_id)
                .expect("read transaction exists");
            assert!(
                read.arrived_at >= write.delivered_at.unwrap(),
                "source {source} read {read_id} must arrive after write {write_id} is acknowledged"
            );
        }
    }

    let timing = config().snapshot().timing;
    let first_prepare = timing.t_refi.0 - timing.t_rp.0;
    let earliest_refresh_end = first_prepare + timing.t_rfc.0;
    assert!(
        run.transactions
            .iter()
            .any(|tx| tx.delivered_at.unwrap() < first_prepare),
        "some arrivals must deliver before the first refresh window"
    );
    assert!(
        run.transactions
            .iter()
            .any(|tx| tx.delivered_at.unwrap() > earliest_refresh_end),
        "activity must continue past the earliest possible refresh completion"
    );
    assert!(
        run.tick > LATER_TICK,
        "later scheduled activity must prevent premature idle"
    );
    assert!(
        run.transactions
            .iter()
            .any(|tx| tx.request.id == 10 && tx.arrived_at == LATER_TICK),
        "the later write must retain its scheduled arrival"
    );
}

#[test]
fn buffer_retry_survives_a_later_parent_slot_conflict() {
    for write in [false, true] {
        let mut settings = settings();
        settings.write_buffer = NonZeroUsize::new(2).unwrap();
        settings.write_low_threshold = NonZeroUsize::MIN;
        settings.write_high_threshold = NonZeroUsize::MIN;
        settings.read_buffer = NonZeroUsize::new(2).unwrap();
        settings.max_parent_requests = NonZeroUsize::new(2).unwrap();
        let mut source = ScriptSource {
            actions: [(1, 0, 64), (2, 128, 128), (3, 64, 64)]
                .into_iter()
                .map(|(id, offset, size)| SourceAction::Send {
                    at: 0,
                    id,
                    address: PhysicalAddress(BASE + offset),
                    operation: if write {
                        Operation::Write {
                            data: vec![id as u8; size],
                        }
                    } else {
                        Operation::Read { size }
                    },
                })
                .collect(),
            ..ScriptSource::default()
        };
        let mut system = System::new(vec![0]).unwrap();
        system
            .mount(MemoryConfig::NativeDram {
                config: config(),
                settings,
            })
            .unwrap();
        system.add_source(0, 0, &mut source).unwrap();
        let run = system
            .run(RunLimits {
                events: 10000,
                ticks: 1_000_000_000_000,
            })
            .unwrap();
        assert!(run.drain_complete);
        assert!(run.stats.retries > 0);
        assert_eq!(source.received.len(), 3);
    }
}

#[test]
fn mixed_burst_accounting_survives_backpressure_and_refresh() {
    for seed in 1..=8u64 {
        let mut random = seed;
        let mut bursts = [0u64; 2];
        let mut source = ScriptSource::default();
        for id in 0..160 {
            random = random.wrapping_mul(6364136223846793005).wrapping_add(1);
            let offset = ((random >> 32) % 4) * 131072 + ((random >> 24) % 8) * 64 + (random % 32);
            let size = ((random >> 16) % 128 + 1) as usize;
            let write = random >> 63 != 0;
            bursts[usize::from(write)] += ((offset % 64) + size as u64).div_ceil(64);
            source.actions.push(SourceAction::Send {
                at: (id / 80) * 8_000_000,
                id,
                address: PhysicalAddress(BASE + offset),
                operation: if write {
                    Operation::Write {
                        data: vec![id as u8; size],
                    }
                } else {
                    Operation::Read { size }
                },
            });
        }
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
                events: 100_000,
                ticks: 100_000_000,
            })
            .unwrap();
        assert!(run.drain_complete, "seed {seed}");
        assert_eq!(source.received.len(), 160);
        assert_eq!(
            source.received.iter().map(|r| r.1).collect::<BTreeSet<_>>(),
            (0..160).collect()
        );
        let stats = &run.layers[&format!("native_dram/{BASE:#x}")];
        assert_eq!(stats["reads"] + stats["writes"], 160);
        assert_eq!(stats["completed"], 160);
        assert_eq!(
            stats["read_rejections"] + stats["write_rejections"],
            run.stats.rejected
        );
        assert_eq!(stats["read_bursts"] + stats["forwarded"], bursts[0]);
        assert_eq!(stats["write_bursts"] + stats["merged"], bursts[1]);
        assert_eq!(
            stats["row_hits"] + stats["row_conflicts"] + stats["row_misses"],
            stats["read_bursts"] + stats["write_bursts"]
        );
        assert!(stats["peak_read_buffer"] <= 4 && stats["peak_write_buffer"] <= 4);
        assert!(stats["refresh_ticks"] >= config().snapshot().timing.t_rfc.0);
        assert!(stats["switches"] > 0 && stats["wait_ticks"] > 0 && stats["service_ticks"] > 0);
    }
}

#[test]
fn two_cores_dma_and_deep_input_queue_replay_across_dram_backpressure() {
    use gem5rs::devices::dma::{Config as DmaConfig, MemoryMover, Register, START, Status};
    const MMIO: u64 = 4096;
    const FROM: u64 = BASE + 0x10000;
    const TO: u64 = FROM + 128;
    let run = |events| {
        let limits = RunLimits {
            events,
            ticks: 100_000_000,
        };
        let mut system = System::new(vec![0, 1, 2, 3]).unwrap();
        system
            .mount(MemoryConfig::NativeDram {
                config: config(),
                settings: settings(),
            })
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
        let bytes: Vec<_> = std::iter::repeat_n(0x13_u32, 128)
            .chain(program)
            .flat_map(u32::to_le_bytes)
            .collect();
        let clock = gem5rs::clock::CpuClock::new(Tick(1000)).unwrap();
        for id in 0..2 {
            let pc = BASE + id as u64 * 8192;
            system.load_ram(pc, &bytes).unwrap();
            system
                .add_cpu_source(id, 0, gem5rs::cpu::BlockingCore::new(pc, BASE + MIB, clock))
                .unwrap();
        }
        let dma = MemoryMover::new(DmaConfig {
            shared_start: PhysicalAddress(FROM),
            shared_bytes: 256,
            window: NonZeroUsize::new(4).unwrap(),
        })
        .unwrap();
        system.load_ram(FROM, &[0x5a; 128]).unwrap();
        system
            .mount(MemoryMount::device(
                PhysicalAddress(MMIO),
                Register::SPAN,
                FixedTarget::new(&[1], dma.mmio(3, NonZeroU64::MIN)).unwrap(),
            ))
            .unwrap();
        system.add_source(3, 0, dma.source()).unwrap();
        let registers = [
            (Register::Source, FROM),
            (Register::Destination, TO),
            (Register::Length, 128),
            (Register::Command, START),
        ];
        let commands = registers
            .into_iter()
            .enumerate()
            .map(|(index, (register, value))| SourceAction::Send {
                at: index as u64,
                id: 256 + index as u64,
                address: PhysicalAddress(MMIO + register as u64),
                operation: Operation::Write {
                    data: value.to_le_bytes().to_vec(),
                },
            });
        let traffic = ScriptSource {
            actions: (0..256)
                .map(|id| SourceAction::Send {
                    at: id,
                    id,
                    address: PhysicalAddress(BASE + 16384 + 64 * id),
                    operation: Operation::Read { size: 64 },
                })
                .chain(commands)
                .collect(),
            ..ScriptSource::default()
        };
        system.add_source(2, 0, traffic).unwrap();
        let report = system
            .run_with_pauses(limits, |count, boundary| {
                assert!(count < 1_000_000 && boundary.0 < limits.ticks);
                Ok(Some(limits))
            })
            .unwrap();
        assert_eq!(dma.status(), Status::Done);
        report
    };
    let continuous = run(1_000_000);
    assert_eq!(continuous.stop, StopReason::Exit(42));
    assert!(continuous.drain_complete);
    assert!(continuous.stats.retries > 0);
    let completed: BTreeSet<_> = continuous
        .transactions
        .iter()
        .filter(|tx| tx.request.source == 2 && tx.request.id < 256 && tx.delivered_at.is_some())
        .map(|tx| tx.request.id)
        .collect();
    assert!(completed.into_iter().eq(0..256));
    let transfers: Vec<_> = continuous
        .transactions
        .iter()
        .filter(|tx| tx.request.source == 3)
        .collect();
    let start = transfers
        .iter()
        .map(|tx| tx.accepted_at.unwrap())
        .min()
        .unwrap();
    let end = transfers
        .iter()
        .map(|tx| tx.delivered_at.unwrap())
        .max()
        .unwrap();
    let mut written = BTreeSet::new();
    for tx in transfers {
        if let Operation::Write { data } = &tx.request.operation {
            assert_eq!(tx.result, Some(ResponseResult::WriteAck));
            assert!(data.iter().all(|&byte| byte == 0x5a));
            written.extend(tx.request.address.0..tx.request.address.0 + data.len() as u64);
        }
    }
    assert!(written.into_iter().eq(TO..TO + 128));
    for core in 0..2 {
        assert!(
            continuous
                .transactions
                .iter()
                .any(|tx| tx.request.source == core
                    && tx.accepted_at.is_some_and(|at| at < end)
                    && tx.delivered_at.is_some_and(|at| at > start))
        );
    }
    assert_eq!(run(31), continuous);
}

#[test]
fn rejected_multiburst_write_unblocks_its_dependent_read_before_input_finishes() {
    for at in [0, 20_000, 7_800_000] {
        let mut source = CausalSource {
            initial: vec![
                SourceAction::Send {
                    at: 0,
                    id: 1,
                    address: PhysicalAddress(BASE),
                    operation: Operation::Write { data: vec![1; 64] },
                },
                SourceAction::Send {
                    at,
                    id: 2,
                    address: PhysicalAddress(SECOND_BASE),
                    operation: Operation::Write { data: vec![2; 128] },
                },
            ],
            read_after_write: BTreeMap::from([(2, (3, PhysicalAddress(SECOND_BASE), 128))]),
            outstanding: BTreeSet::new(),
            received: Vec::new(),
            finished: false,
        };
        let mut system = System::new(vec![0]).unwrap();
        system
            .mount(MemoryConfig::NativeDram {
                config: config(),
                settings: ControllerSettings {
                    write_buffer: NonZeroUsize::new(2).unwrap(),
                    write_low_threshold: NonZeroUsize::MIN,
                    write_high_threshold: NonZeroUsize::MIN,
                    ..settings()
                },
            })
            .unwrap();
        system.add_source(0, 0, &mut source).unwrap();
        let run = system
            .run(RunLimits {
                events: 1000,
                ticks: at + 1_000_000,
            })
            .unwrap();
        assert_eq!(run.stop, StopReason::Idle, "at {at}");
        assert!(run.drain_complete && source.finished);
        assert_eq!(run.stats.accepted, 3);
        assert_eq!(run.stats.rejected, 1);
        assert_eq!(run.stats.retries, 1);
        assert_eq!(
            source.received,
            vec![
                (1, ResponseResult::WriteAck),
                (2, ResponseResult::WriteAck),
                (3, ResponseResult::ReadData(vec![2; 128].into())),
            ]
        );
    }
}

#[test]
fn mixed_atomics_reads_and_writes_preserve_data_across_retries_and_refresh() {
    const ATOMIC_COUNT: usize = 32;
    const WORD_COUNT: usize = 16;
    const ATOMIC_ADDRESS: u64 = BASE + 0x10000;
    const WORD_BASE: u64 = BASE + 0x20000;
    const WORD_SIZE: usize = 64;
    const READ_AT: u64 = 200_000_000;
    const FINAL_AT: u64 = 400_000_000;

    let mut actions = Vec::new();
    for id in 0..ATOMIC_COUNT as u64 {
        actions.push(SourceAction::Send {
            at: 0,
            id,
            address: PhysicalAddress(ATOMIC_ADDRESS),
            operation: Operation::Atomic {
                kind: AtomicKind::Add,
                width: AtomicWidth::Double,
                operand: 1,
            },
        });
    }
    for index in 0..WORD_COUNT as u64 {
        let address = WORD_BASE + index * 128;
        actions.push(SourceAction::Send {
            at: 0,
            id: 100 + index,
            address: PhysicalAddress(address),
            operation: Operation::Write {
                data: vec![index as u8; WORD_SIZE],
            },
        });
        actions.push(SourceAction::Send {
            at: READ_AT,
            id: 200 + index,
            address: PhysicalAddress(address),
            operation: Operation::Read { size: WORD_SIZE },
        });
    }
    actions.push(SourceAction::Send {
        at: FINAL_AT,
        id: 999,
        address: PhysicalAddress(ATOMIC_ADDRESS),
        operation: Operation::Read { size: 8 },
    });
    let mut source = ScriptSource {
        actions,
        ..ScriptSource::default()
    };
    let mut system = System::new(vec![0]).unwrap();
    system
        .mount(MemoryConfig::NativeDram {
            config: config(),
            settings: ControllerSettings {
                read_buffer: NonZeroUsize::new(2).unwrap(),
                write_buffer: NonZeroUsize::new(2).unwrap(),
                write_low_threshold: NonZeroUsize::MIN,
                write_high_threshold: NonZeroUsize::MIN,
                max_parent_requests: NonZeroUsize::new(8).unwrap(),
                ..settings()
            },
        })
        .unwrap();
    let initial = 0x10u64;
    system
        .load_ram(ATOMIC_ADDRESS, &initial.to_le_bytes())
        .unwrap();
    system.add_source(0, 0, &mut source).unwrap();

    let run = system
        .run(RunLimits {
            events: 500_000,
            ticks: 1_000_000_000,
        })
        .unwrap();
    assert_eq!(run.stop, StopReason::Idle);
    assert!(run.drain_complete);
    assert_eq!(run.outstanding, 0);
    assert!(
        run.stats.rejected > 0 && run.stats.retries > 0,
        "mixed traffic must exercise backpressure"
    );
    assert_eq!(
        run.stats.accepted,
        (ATOMIC_COUNT + 2 * WORD_COUNT + 1) as u64
    );
    assert_eq!(source.received.len(), ATOMIC_COUNT + 2 * WORD_COUNT + 1);
    assert_eq!(
        source
            .received
            .iter()
            .map(|(_, id, _)| *id)
            .collect::<BTreeSet<_>>(),
        (0..ATOMIC_COUNT as u64)
            .chain(100..116)
            .chain(200..216)
            .chain(std::iter::once(999))
            .collect()
    );
    for &(at, id, _) in &source.received {
        if (200..=215).contains(&id) {
            assert!(at >= READ_AT, "read {id} arrived before its schedule");
        }
        if id == 999 {
            assert!(at >= FINAL_AT, "final read arrived before its schedule");
        }
    }
    let stats = &run.layers[&format!("native_dram/{BASE:#x}")];
    assert_eq!(stats["reads"], (WORD_COUNT + 1) as u64);
    assert_eq!(stats["writes"], (ATOMIC_COUNT + WORD_COUNT) as u64);
    assert_eq!(
        stats["completed"],
        ATOMIC_COUNT as u64 + 2 * WORD_COUNT as u64 + 1
    );
    assert_eq!(
        stats["read_rejections"] + stats["write_rejections"],
        run.stats.rejected
    );
    assert!(
        stats["refreshes"] > 1,
        "long timeline must include periodic refreshes"
    );
    assert!(
        stats["row_hits"] + stats["row_conflicts"] + stats["row_misses"]
            == stats["read_bursts"] + stats["write_bursts"]
    );
    assert!(stats["merged"] > 0 && stats["switches"] > 0);

    let mut old_values = BTreeSet::new();
    for (_, id, result) in &source.received {
        match *id {
            id if id < ATOMIC_COUNT as u64 => {
                let ResponseResult::ReadData(bytes) = result else {
                    panic!("atomic {id} returned {result:?}");
                };
                let value = u64::from_le_bytes(bytes.as_slice().try_into().unwrap());
                assert!(
                    old_values.insert(value),
                    "duplicate atomic old value {value}"
                );
            }
            100..=115 => assert_eq!(result, &ResponseResult::WriteAck),
            id @ 200..=215 => {
                let index = (id - 200) as u8;
                assert_eq!(
                    result,
                    &ResponseResult::ReadData(vec![index; WORD_SIZE].into())
                );
            }
            999 => assert_eq!(
                result,
                &ResponseResult::ReadData((initial + ATOMIC_COUNT as u64).to_le_bytes().into())
            ),
            id => panic!("unexpected response id {id}"),
        }
    }
    assert_eq!(
        old_values,
        (initial..initial + ATOMIC_COUNT as u64).collect()
    );
}
