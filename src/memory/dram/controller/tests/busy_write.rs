use super::*;

use std::collections::HashMap;

#[derive(serde::Deserialize)]
struct Reference {
    aperture: u64,
    stop_tick: u64,
    final_pending: usize,
    settings: Settings,
    arrivals: Vec<Arrival>,
    accepts: Vec<Identity>,
    responses: Vec<Identity>,
    activate: Vec<Activate>,
    columns: Vec<Column>,
    ready: Vec<Ready>,
    refreshes: Vec<Refresh>,
}

#[derive(serde::Deserialize)]
struct Settings {
    read_buffer: usize,
    write_buffer: usize,
    write_low_threshold: usize,
    write_high_threshold: usize,
    min_reads_per_switch: usize,
    min_writes_per_switch: usize,
    frontend_latency: u64,
    backend_latency: u64,
}

#[derive(serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
struct Identity {
    tick: u64,
    source: u64,
    sequence: u64,
}

#[derive(serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Operation {
    Read,
    Write,
}

#[derive(serde::Deserialize)]
struct Arrival {
    tick: u64,
    source: u64,
    sequence: u64,
    op: Operation,
    address: u64,
    size: usize,
}

#[derive(serde::Deserialize)]
struct Activate {
    bank: u32,
    row: u64,
    at: u64,
}

#[derive(serde::Deserialize)]
struct Column {
    bank: u32,
    row: u64,
    direction: Operation,
    address: u64,
    issued_at: u64,
}

#[derive(serde::Deserialize)]
struct Ready {
    address: u64,
    ready_at: u64,
}

#[derive(serde::Deserialize)]
struct Refresh {
    precharge_at: u64,
    refresh_at: u64,
}

const REFERENCE: &str = include_str!("../../../../../tools/reference/fixtures/busy_write.json");

#[test]
fn busy_write_across_refresh_matches_pinned_reference() {
    let reference: Reference =
        serde_json::from_str(REFERENCE).expect("busy-write reference fixture must parse");
    let settings = ControllerSettings::ddr4_2400_8x8(1_000_000_000_000).unwrap();
    assert_eq!(settings.read_buffer.get(), reference.settings.read_buffer);
    assert_eq!(settings.write_buffer.get(), reference.settings.write_buffer);
    assert_eq!(
        settings.write_low_threshold.get(),
        reference.settings.write_low_threshold
    );
    assert_eq!(
        settings.write_high_threshold.get(),
        reference.settings.write_high_threshold
    );
    assert_eq!(
        settings.min_reads_per_switch,
        reference.settings.min_reads_per_switch
    );
    assert_eq!(
        settings.min_writes_per_switch,
        reference.settings.min_writes_per_switch
    );
    assert_eq!(
        settings.frontend_latency,
        Tick(reference.settings.frontend_latency)
    );
    assert_eq!(
        settings.backend_latency,
        Tick(reference.settings.backend_latency)
    );

    let config = Config::ddr4_2400_8x8(
        PhysicalAddress(0)..PhysicalAddress(reference.aperture),
        1_000_000_000_000,
    )
    .unwrap();
    let source_by_sequence: HashMap<u64, u64> = reference
        .arrivals
        .iter()
        .map(|arrival| (arrival.sequence, arrival.source))
        .collect();
    let mut controller = Controller::<()>::new(config, settings, Tick(0)).unwrap();
    let end = Tick(reference.stop_tick);
    let mut next_arrival = 0;
    let mut accepted = Vec::new();
    let mut responses = Vec::new();
    let mut commands = Vec::new();
    let mut wakes: HashMap<u64, (usize, usize)> = HashMap::new();
    let mut last_tick = Tick(0);

    loop {
        let wake = controller.next_wake();
        let arrival = reference.arrivals.get(next_arrival);
        let admit_now = match arrival {
            Some(arrival) => arrival.tick <= end.0 && wake.is_none_or(|wake| arrival.tick < wake.0),
            None => false,
        };
        if admit_now {
            let arrival = arrival.expect("arrival was selected");
            assert!(
                arrival.tick >= last_tick.0,
                "arrival must follow the advanced controller time"
            );
            let id = TargetRequestId(arrival.sequence);
            match arrival.op {
                Operation::Read => controller
                    .admit_read(
                        Tick(arrival.tick),
                        PhysicalAddress(arrival.address),
                        arrival.size,
                    )
                    .unwrap()
                    .expect("reference read must be admitted")
                    .commit(id, ()),
                Operation::Write => controller
                    .admit_write(
                        Tick(arrival.tick),
                        PhysicalAddress(arrival.address),
                        arrival.size,
                    )
                    .unwrap()
                    .expect("reference write must be admitted")
                    .commit(id, ()),
            }
            accepted.push(Identity {
                tick: arrival.tick,
                source: arrival.source,
                sequence: arrival.sequence,
            });
            next_arrival += 1;
            continue;
        }
        match wake {
            Some(tick) if tick.0 <= end.0 => {
                assert!(
                    tick.0 >= last_tick.0,
                    "controller time must advance monotonically"
                );
                let before = controller.pending();
                let advance = controller.advance(tick).unwrap();
                let after = controller.pending();
                wakes
                    .entry(tick.0)
                    .and_modify(|record| record.1 = after)
                    .or_insert((before, after));
                last_tick = tick;
                commands.extend(advance.commands);
                responses.extend(advance.due.into_iter().map(|(id, ())| {
                    let sequence = id.0;
                    let source = *source_by_sequence
                        .get(&sequence)
                        .expect("DRAM response must map to a frozen input sequence");
                    Identity {
                        tick: tick.0,
                        source,
                        sequence,
                    }
                }));
            }
            _ => break,
        }
    }

    assert_eq!(accepted, reference.accepts);
    assert_eq!(responses, reference.responses);

    let mut activate = Vec::new();
    let mut columns = Vec::new();
    let mut precharge = Vec::new();
    let mut refresh = Vec::new();
    for command in &commands {
        match command.command {
            Command::Activate { bank, row } => {
                activate.push((bank.0, row.0, command.issue_at.0));
            }
            Command::Precharge { .. } => {
                panic!("reference sequence contains no explicit per-bank precharge")
            }
            Command::PrechargeAll => precharge.push(command.issue_at.0),
            Command::Read { bank, row } => {
                columns.push((bank.0, row.0, Operation::Read, command.issue_at.0));
            }
            Command::Write { bank, row } => {
                columns.push((bank.0, row.0, Operation::Write, command.issue_at.0));
            }
            Command::Refresh => refresh.push(command.issue_at.0),
        }
    }

    let expected_activate: Vec<(u32, u64, u64)> = reference
        .activate
        .iter()
        .map(|activate| (activate.bank, activate.row, activate.at))
        .collect();
    assert_eq!(activate, expected_activate);

    let expected_columns: Vec<(u32, u64, Operation, u64)> = reference
        .columns
        .iter()
        .map(|column| (column.bank, column.row, column.direction, column.issued_at))
        .collect();
    assert_eq!(columns, expected_columns);

    let expected_precharge: Vec<u64> = reference
        .refreshes
        .iter()
        .map(|refresh| refresh.precharge_at)
        .collect();
    assert_eq!(precharge, expected_precharge);
    let expected_refresh: Vec<u64> = reference
        .refreshes
        .iter()
        .map(|refresh| refresh.refresh_at)
        .collect();
    assert_eq!(refresh, expected_refresh);

    let direction_by_address: HashMap<u64, Operation> = reference
        .columns
        .iter()
        .map(|column| (column.address, column.direction))
        .collect();
    for ready in &reference.ready {
        let (before, after) = wakes.get(&ready.ready_at).copied().unwrap_or_else(|| {
            panic!(
                "reference ready deadline {} for address {} is not a native advance wake",
                ready.ready_at, ready.address
            )
        });
        let direction = direction_by_address
            .get(&ready.address)
            .expect("every reference ready address must match a column");
        if *direction == Operation::Write {
            assert_eq!(
                before.checked_sub(after),
                Some(1),
                "write ready at {} for address {} must retire exactly one obligation",
                ready.ready_at,
                ready.address
            );
        }
    }

    assert_eq!(controller.pending(), reference.final_pending);
}
