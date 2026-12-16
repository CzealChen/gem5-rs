use super::*;
use std::collections::BTreeMap;

const DRAIN_TICK: Tick = Tick(55_000_000);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    NextEvent,
    JumpAhead,
}

#[derive(Clone, Debug)]
struct Arrival {
    tick: Tick,
    id: TargetRequestId,
    address: PhysicalAddress,
    size: usize,
    direction: Direction,
    payload: u8,
}

#[derive(Default)]
struct Trace {
    commands: Vec<PreparedCommand>,
    completions: Vec<(TargetRequestId, u8)>,
    checkpoints: Vec<(Tick, usize, Option<Tick>)>,
}

fn read(id: u64, tick: u64, address: u64) -> Arrival {
    Arrival {
        tick: Tick(tick),
        id: TargetRequestId(id),
        address: PhysicalAddress(address),
        size: 8,
        direction: Direction::Read,
        payload: id as u8,
    }
}

fn write(id: u64, tick: u64, address: u64) -> Arrival {
    Arrival {
        tick: Tick(tick),
        id: TargetRequestId(id),
        address: PhysicalAddress(address),
        size: 8,
        direction: Direction::Write,
        payload: id as u8,
    }
}

fn drive(mode: Mode, arrivals: &[Arrival]) -> Trace {
    let settings = ControllerSettings {
        max_parent_requests: NonZeroUsize::new(16).unwrap(),
        ..settings()
    };
    let mut controller = Controller::<u8>::new(config(), settings, Tick(0)).unwrap();
    let mut trace = Trace::default();
    let mut next_arrival = 0usize;
    let mut drained = false;
    let mut cursor = Tick(0);

    for _ in 0..10_000 {
        let arrival_tick = arrivals.get(next_arrival).map(|arrival| arrival.tick);
        let drain_at = (!drained).then_some(DRAIN_TICK);
        let input_tick = match (arrival_tick, drain_at) {
            (Some(arrival), Some(drain)) => Some(arrival.min(drain)),
            (arrival, drain) => arrival.or(drain),
        };
        let next = match mode {
            Mode::NextEvent => match (controller.next_wake(), input_tick) {
                (Some(wake), Some(input)) => Some(wake.min(input)),
                (wake, input) => wake.or(input),
            },
            Mode::JumpAhead => input_tick.or_else(|| controller.next_wake()),
        };
        let Some(tick) = next else {
            break;
        };
        assert!(
            tick.0 >= cursor.0,
            "controller time must advance monotonically"
        );

        let advance = controller.advance(tick).unwrap();
        trace.commands.extend(advance.commands);
        trace.completions.extend(advance.due);

        let consumes_arrival = next_arrival < arrivals.len() && arrivals[next_arrival].tick == tick;
        let applies_drain = !drained && DRAIN_TICK == tick;
        if consumes_arrival {
            while next_arrival < arrivals.len() && arrivals[next_arrival].tick == tick {
                let arrival = &arrivals[next_arrival];
                match arrival.direction {
                    Direction::Read => controller
                        .admit_read(arrival.tick, arrival.address, arrival.size)
                        .unwrap()
                        .expect("lifecycle read must be admitted")
                        .commit(arrival.id, arrival.payload),
                    Direction::Write => controller
                        .admit_write(arrival.tick, arrival.address, arrival.size)
                        .unwrap()
                        .expect("lifecycle write must be admitted")
                        .commit(arrival.id, arrival.payload),
                }
                next_arrival += 1;
            }
        }
        if applies_drain {
            controller.begin_drain(tick).unwrap();
            drained = true;
        }

        if consumes_arrival || applies_drain {
            trace
                .checkpoints
                .push((tick, controller.pending(), controller.next_wake()));
        } else {
            let progressed = controller.next_wake().is_none_or(|wake| wake.0 > tick.0);
            assert!(
                progressed,
                "wake-only advance at {} made no progress: next {:?}",
                tick.0,
                controller.next_wake()
            );
        }

        cursor = tick;
        if next_arrival == arrivals.len() && drained && controller.pending() == 0 {
            break;
        }
    }

    assert!(drained, "driver must apply the explicit drain");
    assert_eq!(
        next_arrival,
        arrivals.len(),
        "driver must consume every arrival"
    );
    assert_eq!(controller.pending(), 0, "driver must drain all work");
    trace
}

fn column(command: &PreparedCommand) -> bool {
    matches!(
        command.command,
        Command::Read { .. } | Command::Write { .. }
    )
}

#[test]
fn jump_ahead_matches_next_event_across_refreshes_and_explicit_drain() {
    let arrivals = vec![
        read(0, 0, 0),
        read(1, 1_000_000, 8_192),
        write(2, 7_780_000, 0),
        write(3, 7_781_000, 64),
        write(4, 7_782_000, 8_192),
        read(5, 7_800_000, 131_072),
        write(6, 8_200_000, 128),
        read(7, 8_500_000, 0),
        read(8, 40_000_000, 0),
        read(9, 46_700_000, 8_192),
        write(10, 46_730_000, 16_384),
        read(11, 54_000_000, 131_072),
    ];
    let next_event = drive(Mode::NextEvent, &arrivals);
    let jump_ahead = drive(Mode::JumpAhead, &arrivals);

    assert_eq!(
        jump_ahead.commands, next_event.commands,
        "command stream diverged between advancement modes"
    );
    assert_eq!(
        jump_ahead.completions, next_event.completions,
        "completion identity or payload order diverged between advancement modes"
    );
    assert_eq!(
        jump_ahead.checkpoints, next_event.checkpoints,
        "pending or next_wake diverged at a shared checkpoint"
    );

    let expected: BTreeMap<u64, u8> = arrivals
        .iter()
        .map(|arrival| (arrival.id.0, arrival.payload))
        .collect();
    let actual: BTreeMap<u64, u8> = next_event
        .completions
        .iter()
        .map(|(id, payload)| (id.0, *payload))
        .collect();
    assert_eq!(
        next_event.completions.len(),
        arrivals.len(),
        "every admitted request must complete exactly once"
    );
    assert_eq!(
        actual, expected,
        "completion ids and payloads must match every arrival"
    );

    let reads = next_event
        .commands
        .iter()
        .filter(|command| matches!(command.command, Command::Read { .. }))
        .count();
    let writes = next_event
        .commands
        .iter()
        .filter(|command| matches!(command.command, Command::Write { .. }))
        .count();
    assert_eq!(
        (reads, writes),
        (7, 5),
        "no-merge/no-forwarding scenario must issue exactly 7 RD and 5 WR"
    );

    let timing = config().snapshot().timing;
    let refreshes: Vec<Tick> = next_event
        .commands
        .iter()
        .filter_map(|command| match command.command {
            Command::Refresh => Some(command.issue_at),
            _ => None,
        })
        .collect();
    assert!(
        refreshes.len() >= 6,
        "scenario must cross several refreshes, saw {}",
        refreshes.len()
    );
    for refresh in &refreshes {
        let done = Tick(refresh.0 + timing.t_rfc.0);
        assert!(
            !next_event.commands.iter().any(|command| column(command)
                && command.issue_at >= *refresh
                && command.issue_at < done),
            "column command issued inside tRFC after refresh at {}",
            refresh.0
        );
    }

    let first_prepare = Tick(timing.t_refi.0 - timing.t_rp.0);
    let first_done = Tick(refreshes[0].0 + timing.t_rfc.0);
    assert!(
        next_event
            .commands
            .iter()
            .any(|command| column(command) && command.issue_at < first_prepare),
        "scenario must contain traffic before the first refresh prepare"
    );
    assert!(
        next_event
            .commands
            .iter()
            .any(|command| column(command) && command.issue_at >= first_done),
        "scenario must contain traffic after the first refresh"
    );
    let idle_gap_refreshes = refreshes
        .iter()
        .filter(|refresh| refresh.0 > first_done.0 && refresh.0 < 40_000_000)
        .count();
    assert!(
        idle_gap_refreshes >= 2,
        "idle gap must cross at least two refreshes, saw {idle_gap_refreshes}"
    );
    assert!(
        next_event
            .commands
            .iter()
            .any(|command| matches!(command.command, Command::Write { .. })
                && command.issue_at >= DRAIN_TICK),
        "explicit drain must issue the deferred write"
    );
}

#[test]
fn mixed_rows_obey_bank_and_rank_deadlines_across_refresh() {
    let snapshot = config().snapshot();
    let timing = snapshot.timing;
    let geometry = snapshot.geometry;
    let mut arrivals = Vec::new();
    for group in 0..50 {
        for lane in 0..4 {
            let id = group * 4 + lane;
            let at = group * 1_000_000;
            let bank = (lane + group % 2) % 3;
            let row = (group / 2 + lane) % 4;
            let address = (row * u64::from(geometry.banks_per_rank) + bank)
                * geometry.row_buffer_bytes
                + lane * 64;
            arrivals.push(if lane == 3 {
                write(id, at, address)
            } else {
                read(id, at, address)
            });
        }
    }
    let mut trace = drive(Mode::NextEvent, &arrivals);
    assert_eq!(trace.completions.len(), arrivals.len());
    assert_eq!(trace.commands, drive(Mode::JumpAhead, &arrivals).commands);
    trace.commands.sort_by_key(|c| c.issue_at);
    let mut open = BTreeMap::new();
    let mut next_activate = vec![0; geometry.banks_per_rank as usize];
    let mut activations = Vec::new();
    let mut available = 0;
    let mut next_column = 0;
    for prepared in trace.commands {
        let at = prepared.issue_at.0;
        assert!(at >= available);
        match prepared.command {
            Command::Activate { bank, row } => {
                assert!(at >= next_activate[bank.0 as usize]);
                assert!(open.insert(bank.0, (row, at)).is_none());
                let limit = timing.activation_limit as usize;
                if activations.len() >= limit {
                    assert!(at >= activations[activations.len() - limit] + timing.t_xaw.0);
                }
                activations.push(at);
            }
            Command::Read { bank, row } | Command::Write { bank, row } => {
                let (active, since) = open[&bank.0];
                assert_eq!(row, active);
                let delay = if matches!(prepared.command, Command::Read { .. }) {
                    timing.t_rcd
                } else {
                    timing.t_rcd_wr
                };
                assert!(at >= since + delay.0 && at >= next_column);
                next_column = at + timing.t_burst.0;
            }
            Command::Precharge { bank } => {
                let (_, since) = open.remove(&bank.0).unwrap();
                assert!(at >= since + timing.t_ras.0);
                next_activate[bank.0 as usize] = at + timing.t_rp.0;
            }
            Command::PrechargeAll | Command::PrechargeAllRank { .. } => {
                for (bank, (_, since)) in std::mem::take(&mut open) {
                    assert!(at >= since + timing.t_ras.0);
                    next_activate[bank as usize] = at + timing.t_rp.0;
                }
            }
            Command::Refresh | Command::RefreshRank { .. } => {
                assert!(open.is_empty());
                assert!(next_activate.iter().all(|ready| at >= *ready));
                available = at + timing.t_rfc.0;
            }
        }
    }
}
