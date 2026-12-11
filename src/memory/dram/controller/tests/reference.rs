use super::*;

use std::collections::HashMap;

#[derive(serde::Deserialize)]
pub(super) struct Reference {
    pub(super) aperture: u64,
    pub(super) stop_tick: u64,
    pub(super) final_pending: usize,
    pub(super) settings: Settings,
    pub(super) arrivals: Vec<Arrival>,
    pub(super) accepts: Vec<Identity>,
    pub(super) refuses: Vec<Identity>,
    pub(super) retries: Vec<Retry>,
    pub(super) host_ready: Vec<Identity>,
    pub(super) activate: Vec<Activate>,
    pub(super) columns: Vec<Column>,
    pub(super) ready: Vec<Ready>,
    pub(super) refreshes: Vec<Refresh>,
}

#[derive(serde::Deserialize)]
pub(super) struct Settings {
    pub(super) read_buffer: usize,
    pub(super) write_buffer: usize,
    pub(super) write_low_threshold: usize,
    pub(super) write_high_threshold: usize,
    pub(super) min_reads_per_switch: usize,
    pub(super) min_writes_per_switch: usize,
    pub(super) frontend_latency: u64,
    pub(super) backend_latency: u64,
}

#[derive(serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Identity {
    pub(super) tick: u64,
    pub(super) source: u64,
    pub(super) sequence: u64,
}

#[derive(serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Retry {
    pub(super) tick: u64,
    pub(super) source: u64,
    pub(super) sequence: u64,
    pub(super) ok: bool,
}

#[derive(serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(super) enum Operation {
    Read,
    Write,
}

#[derive(serde::Deserialize)]
pub(super) struct Arrival {
    pub(super) tick: u64,
    pub(super) source: u64,
    pub(super) sequence: u64,
    pub(super) op: Operation,
    pub(super) address: u64,
    pub(super) size: usize,
}

#[derive(serde::Deserialize)]
pub(super) struct Activate {
    pub(super) bank: u32,
    pub(super) row: u64,
    pub(super) at: u64,
}

#[derive(serde::Deserialize)]
pub(super) struct Column {
    pub(super) bank: u32,
    pub(super) row: u64,
    pub(super) direction: Operation,
    pub(super) address: u64,
    pub(super) issued_at: u64,
}

#[derive(serde::Deserialize)]
pub(super) struct Ready {
    pub(super) address: u64,
    pub(super) ready_at: u64,
}

#[derive(serde::Deserialize)]
pub(super) struct Refresh {
    pub(super) precharge_at: u64,
    pub(super) refresh_at: u64,
}

pub(super) struct Replay {
    pub(super) accepted: Vec<Identity>,
    pub(super) refused: Vec<Identity>,
    pub(super) retries: Vec<Retry>,
    pub(super) host_ready: Vec<Identity>,
    pub(super) commands: Vec<PreparedCommand>,
    pub(super) wakes: HashMap<u64, (usize, usize)>,
    pub(super) pending: usize,
}

pub(super) struct Verified {
    pub(super) observation: Replay,
    pub(super) precharge: Vec<u64>,
    pub(super) refresh: Vec<u64>,
}

impl Reference {
    pub(super) fn verify(&self, settings: ControllerSettings, config: Config) -> Verified {
        assert_eq!(settings.read_buffer.get(), self.settings.read_buffer);
        assert_eq!(settings.write_buffer.get(), self.settings.write_buffer);
        assert_eq!(
            settings.write_low_threshold.get(),
            self.settings.write_low_threshold
        );
        assert_eq!(
            settings.write_high_threshold.get(),
            self.settings.write_high_threshold
        );
        assert_eq!(
            settings.min_reads_per_switch,
            self.settings.min_reads_per_switch
        );
        assert_eq!(
            settings.min_writes_per_switch,
            self.settings.min_writes_per_switch
        );
        assert_eq!(
            settings.frontend_latency,
            Tick(self.settings.frontend_latency)
        );
        assert_eq!(
            settings.backend_latency,
            Tick(self.settings.backend_latency)
        );

        let observation = replay(self, settings, config);
        assert_eq!(observation.accepted, self.accepts);
        assert_eq!(observation.refused, self.refuses);
        assert_eq!(observation.retries, self.retries);
        assert_eq!(observation.host_ready, self.host_ready);

        let mut activate = Vec::new();
        let mut columns = Vec::new();
        let mut precharge = Vec::new();
        let mut refresh = Vec::new();
        for command in &observation.commands {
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

        let expected_activate: Vec<(u32, u64, u64)> = self
            .activate
            .iter()
            .map(|activate| (activate.bank, activate.row, activate.at))
            .collect();
        assert_eq!(activate, expected_activate);

        let expected_columns: Vec<(u32, u64, Operation, u64)> = self
            .columns
            .iter()
            .map(|column| (column.bank, column.row, column.direction, column.issued_at))
            .collect();
        assert_eq!(columns, expected_columns);

        for ready in &self.ready {
            assert!(
                observation.wakes.contains_key(&ready.ready_at),
                "reference ready deadline {} for address {} is not a native advance wake",
                ready.ready_at,
                ready.address
            );
        }

        assert_eq!(observation.pending, self.final_pending);

        Verified {
            observation,
            precharge,
            refresh,
        }
    }
}

pub(super) fn assert_write_ready_retirement(reference: &Reference, verified: &Verified) {
    let direction_by_address: HashMap<u64, Operation> = reference
        .columns
        .iter()
        .map(|column| (column.address, column.direction))
        .collect();
    for ready in &reference.ready {
        let (before, after) = verified.observation.wakes[&ready.ready_at];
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
}

fn admit(controller: &mut Controller<()>, arrival: &Arrival, now: Tick) -> bool {
    let id = TargetRequestId(arrival.sequence);
    match arrival.op {
        Operation::Read => controller
            .admit_read(now, PhysicalAddress(arrival.address), arrival.size)
            .expect("reference read admission must validate")
            .map(|admission| admission.commit(id, ()))
            .is_some(),
        Operation::Write => controller
            .admit_write(now, PhysicalAddress(arrival.address), arrival.size)
            .expect("reference write admission must validate")
            .map(|admission| admission.commit(id, ()))
            .is_some(),
    }
}

pub(super) fn replay(
    reference: &Reference,
    settings: ControllerSettings,
    config: Config,
) -> Replay {
    let source_by_sequence: HashMap<u64, u64> = reference
        .arrivals
        .iter()
        .map(|arrival| (arrival.sequence, arrival.source))
        .collect();
    let mut controller = Controller::<()>::new(config, settings, Tick(0)).unwrap();
    let end = Tick(reference.stop_tick);
    let mut now = Tick(0);
    let mut next = 0;
    let mut blocked: Option<usize> = None;
    let mut accepted = Vec::new();
    let mut refused = Vec::new();
    let mut retries = Vec::new();
    let mut host_ready = Vec::new();
    let mut commands = Vec::new();
    let mut wakes: HashMap<u64, (usize, usize)> = HashMap::new();

    loop {
        if blocked.is_none() {
            while let Some(arrival) = reference.arrivals.get(next) {
                if arrival.tick > now.0 {
                    break;
                }
                let pending = controller.pending();
                if admit(&mut controller, arrival, now) {
                    accepted.push(Identity {
                        tick: now.0,
                        source: arrival.source,
                        sequence: arrival.sequence,
                    });
                    next += 1;
                } else {
                    assert_eq!(
                        controller.pending(),
                        pending,
                        "rejected admission must not change pending work"
                    );
                    refused.push(Identity {
                        tick: now.0,
                        source: arrival.source,
                        sequence: arrival.sequence,
                    });
                    blocked = Some(next);
                    break;
                }
            }
        }

        let wake = controller.next_wake();
        let arrival_tick = reference.arrivals.get(next).map(|arrival| arrival.tick);
        let tick = match (blocked, wake, arrival_tick) {
            (Some(_), Some(wake), _) => wake.0,
            (Some(_), None, _) => break,
            (None, Some(wake), Some(arrival)) => wake.0.min(arrival),
            (None, Some(wake), None) => wake.0,
            (None, None, Some(arrival)) => arrival,
            (None, None, None) => break,
        };
        if tick > end.0 {
            break;
        }

        if blocked.is_none() && arrival_tick == Some(tick) && wake.is_none_or(|wake| tick < wake.0)
        {
            now = Tick(tick);
            continue;
        }

        let Some(wake) = wake else {
            break;
        };
        assert!(
            wake.0 >= now.0,
            "controller time must not move backwards from {} to {}",
            now.0,
            wake.0
        );
        let before = controller.pending();
        let advance = controller.advance(wake).unwrap();
        let after = controller.pending();
        wakes
            .entry(wake.0)
            .and_modify(|record| record.1 = after)
            .or_insert((before, after));
        commands.extend(advance.commands);
        host_ready.extend(advance.due.into_iter().map(|(id, ())| {
            let sequence = id.0;
            let source = *source_by_sequence
                .get(&sequence)
                .expect("DRAM host completion must map to a frozen input sequence");
            Identity {
                tick: wake.0,
                source,
                sequence,
            }
        }));
        let retry = advance.retry;
        now = wake;
        match blocked {
            Some(index) => {
                if retry {
                    let arrival = reference
                        .arrivals
                        .get(index)
                        .expect("blocked arrival index must reference an arrival");
                    let pending = controller.pending();
                    let ok = admit(&mut controller, arrival, now);
                    assert!(
                        ok || controller.pending() == pending,
                        "rejected retry must not change pending work"
                    );
                    retries.push(Retry {
                        tick: now.0,
                        source: arrival.source,
                        sequence: arrival.sequence,
                        ok,
                    });
                    if ok {
                        blocked = None;
                        next = index + 1;
                    }
                }
            }
            None => assert!(!retry, "DRAM retry notification without a blocked arrival"),
        }
    }

    Replay {
        accepted,
        refused,
        retries,
        host_ready,
        commands,
        wakes,
        pending: controller.pending(),
    }
}
