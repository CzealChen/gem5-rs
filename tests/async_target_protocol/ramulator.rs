use super::*;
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
        .mount(ramulator_ram(8 * 1024 * 1024 * 1024 + 1))
        .unwrap_err();
    assert!(error.contains("exceeds Ramulator capacity"));
    system.mount(ramulator_ram(4096)).unwrap();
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
    system.mount(ramulator_ram(4096)).unwrap();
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
    system.mount(ramulator_ram(16 * 1024)).unwrap();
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
    system.mount(ramulator_ram(4096)).unwrap();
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
        system.mount(ramulator_ram(4096)).unwrap();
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
        system.mount(ramulator_ram(256 * 1024)).unwrap();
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
    let mut writer = ScriptSource {
        actions: (0..33)
            .map(|id| write(0, id, id * 64, &[0x42; 64]))
            .collect(),
        ..ScriptSource::default()
    };
    let mut source = ScriptSource {
        actions: vec![read(1, 33, 32 * 64, 64), read(1_000_000, 34, 32 * 64, 64)],
        ..ScriptSource::default()
    };
    let mut system = System::new(vec![0, 1]).unwrap();
    system.mount(ramulator_ram(4096)).unwrap();
    system.add_source(0, 0, &mut writer).unwrap();
    system.add_source(1, 0, &mut source).unwrap();
    let run = system.run(DRAM_LIMITS).unwrap();
    assert!(run.drain_complete);
    let rejected = &run.transactions[32];
    assert_eq!(rejected.attempts[0], 0);
    assert!(!rejected.retries.is_empty());
    assert!(rejected.accepted_at.unwrap() > run.transactions[33].accepted_at.unwrap());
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
    system.mount(ramulator_ram(4096)).unwrap();
    system
        .mount(Route {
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
    system.mount(ramulator_ram(4096)).unwrap();
    system
        .mount(Route {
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
