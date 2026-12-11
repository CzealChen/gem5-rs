use gem5rs::address::PhysicalAddress;
use gem5rs::clock::Tick;
use gem5rs::memory::ramulator::{
    DramClock, RAMULATOR_SOURCE_COMMIT, RamulatorAccessKind, RamulatorBackend, RamulatorCompletion,
    RamulatorError, RamulatorGranularity, RamulatorToken, SendOutcome,
};
use serde_json::Value;
use std::num::NonZeroU32;

const PICOSECONDS_PER_SECOND: u64 = 1_000_000_000_000;

fn config_with_buffer_sizes(read_buffer_size: u64, write_buffer_size: u64) -> String {
    let mut config: Value =
        serde_json::from_str(RamulatorBackend::minimal_ddr4_config_json()).unwrap();
    let controller = &mut config["memory_system"]["controllers"][0];
    controller["read_buffer_size"] = Value::from(read_buffer_size);
    controller["write_buffer_size"] = Value::from(write_buffer_size);
    serde_json::to_string(&config).unwrap()
}

fn tick_until_drained(backend: &mut RamulatorBackend, max_cycles: u64) -> Vec<RamulatorCompletion> {
    let mut all = backend.drain_completions().unwrap();
    for _ in 0..max_cycles {
        if backend.is_drained() {
            break;
        }
        backend.tick().unwrap();
        all.extend(backend.drain_completions().unwrap());
    }
    assert!(
        backend.is_drained(),
        "Ramulator did not drain within {max_cycles} cycles (in_flight={})",
        backend.in_flight_count()
    );
    all
}

#[test]
fn initializes_locked_ddr4_config_and_rejects_malformed_config() {
    let identity: Value =
        serde_json::from_str(include_str!("../configs/ramulator/identity.json")).unwrap();
    assert_eq!(RAMULATOR_SOURCE_COMMIT, identity["commit"]);

    let mut backend = RamulatorBackend::from_json(
        RamulatorBackend::minimal_ddr4_config_json(),
        PICOSECONDS_PER_SECOND,
    )
    .unwrap();

    assert_eq!(backend.tx_bytes(), 64);
    assert_eq!(backend.tck_ps(), 833);
    assert_eq!(backend.clock().cycle_ticks(), Tick(833));
    assert_eq!(backend.cycle(), 0);
    assert_eq!(backend.in_flight_count(), 0);
    assert!(backend.is_drained());
    backend.finalize().unwrap();

    let err = RamulatorBackend::from_json("{not valid json", PICOSECONDS_PER_SECOND);
    assert!(matches!(err, Err(RamulatorError::Backend { .. })));

    let missing_frontend = RamulatorBackend::from_json("{}", PICOSECONDS_PER_SECOND);
    assert!(matches!(
        missing_frontend,
        Err(RamulatorError::Backend { .. })
    ));
}

#[test]
fn dram_clock_enforces_exact_integer_conversion_and_checked_overflow() {
    let ps_clock = DramClock::exact(833, PICOSECONDS_PER_SECOND).unwrap();
    assert_eq!(ps_clock.cycle_ticks(), Tick(833));
    assert_eq!(ps_clock.tick_for_cycle(0).unwrap(), Tick(0));
    assert_eq!(ps_clock.tick_for_cycle(10).unwrap(), Tick(8330));
    assert_eq!(ps_clock.next_tick(Tick(833)).unwrap(), Tick(1666));

    let ns_exact = DramClock::exact(1000, 1_000_000_000).unwrap();
    assert_eq!(ns_exact.cycle_ticks(), Tick(1));

    assert!(matches!(
        DramClock::exact(833, 1_000_000_000),
        Err(RamulatorError::InexactClockPeriod { .. })
    ));
    assert!(matches!(
        DramClock::exact(0, PICOSECONDS_PER_SECOND),
        Err(RamulatorError::InvalidClock { .. })
    ));
    assert!(matches!(
        DramClock::exact(833, 0),
        Err(RamulatorError::InvalidClock { .. })
    ));
    assert!(matches!(
        ps_clock.tick_for_cycle(u64::MAX),
        Err(RamulatorError::TickOverflow)
    ));
    assert!(matches!(
        ps_clock.next_tick(Tick(u64::MAX - 10)),
        Err(RamulatorError::TickOverflow)
    ));
}

#[test]
fn granularity_validates_single_burst_bounds_and_duplicate_tokens() {
    let granularity = RamulatorGranularity::new(NonZeroU32::new(64).unwrap());
    assert_eq!(
        granularity
            .validate_access(PhysicalAddress(0x1000), 64)
            .unwrap(),
        64
    );
    assert_eq!(
        granularity
            .validate_access(PhysicalAddress(0x1038), 8)
            .unwrap(),
        8
    );
    assert!(matches!(
        granularity.validate_access(PhysicalAddress(0x1000), 0),
        Err(RamulatorError::InvalidAccessSize { .. })
    ));
    assert!(matches!(
        granularity.validate_access(PhysicalAddress(0x1000), 65),
        Err(RamulatorError::InvalidAccessSize { .. })
    ));
    assert!(matches!(
        granularity.validate_access(PhysicalAddress(0x1038), 16),
        Err(RamulatorError::CrossesTransactionBoundary { .. })
    ));
    assert!(matches!(
        granularity.validate_access(PhysicalAddress(u64::MAX - 3), 8),
        Err(RamulatorError::AddressOverflow)
    ));

    let mut backend = RamulatorBackend::from_json(
        RamulatorBackend::minimal_ddr4_config_json(),
        PICOSECONDS_PER_SECOND,
    )
    .unwrap();
    let first = backend
        .try_send(
            RamulatorToken(7),
            RamulatorAccessKind::Read,
            PhysicalAddress(0x1000),
            64,
            0,
        )
        .unwrap();
    assert_eq!(
        first,
        SendOutcome::Accepted {
            synchronous_completions: 0
        }
    );
    let dup = backend.try_send(
        RamulatorToken(7),
        RamulatorAccessKind::Read,
        PhysicalAddress(0x1040),
        64,
        0,
    );
    assert!(matches!(
        dup,
        Err(RamulatorError::DuplicateToken {
            token: RamulatorToken(7)
        })
    ));
    assert_eq!(backend.in_flight_count(), 1);
    let completions = tick_until_drained(&mut backend, 2000);
    assert_eq!(completions.len(), 1);
    assert_eq!(completions[0].token, RamulatorToken(7));
}

#[test]
fn read_completions_match_stable_tokens_even_for_same_address_and_multi_ingress() {
    let mut backend = RamulatorBackend::from_json(
        RamulatorBackend::minimal_ddr4_config_json(),
        PICOSECONDS_PER_SECOND,
    )
    .unwrap();

    for (token, addr, size, ingress) in [
        (101, 0x1000, 64, 0),
        (102, 0x1000, 64, 1),
        (103, 0x1008, 8, 7),
        (104, 0x20000, 64, 2),
    ] {
        let outcome = backend
            .try_send(
                RamulatorToken(token),
                RamulatorAccessKind::Read,
                PhysicalAddress(addr),
                size,
                ingress,
            )
            .unwrap();
        assert_eq!(
            outcome,
            SendOutcome::Accepted {
                synchronous_completions: 0
            }
        );
    }
    assert_eq!(backend.in_flight_count(), 4);

    let completions = tick_until_drained(&mut backend, 4000);
    assert_eq!(completions.len(), 4);
    assert!(completions.iter().all(|c| !c.synchronous));
    assert!(
        completions
            .iter()
            .all(|c| c.kind == RamulatorAccessKind::Read)
    );
    assert!(completions.iter().all(|c| c.depart_cycle > c.arrive_cycle));

    let mut tokens: Vec<u64> = completions.iter().map(|c| c.token.0).collect();
    tokens.sort_unstable();
    assert_eq!(tokens, vec![101, 102, 103, 104]);
    assert!(backend.is_drained());
}

#[test]
fn full_read_buffer_rejects_without_side_effect_and_succeeds_on_retry() {
    let cfg = config_with_buffer_sizes(2, 2);
    let mut backend = RamulatorBackend::from_json(&cfg, PICOSECONDS_PER_SECOND).unwrap();

    assert_eq!(
        backend
            .try_send(
                RamulatorToken(301),
                RamulatorAccessKind::Read,
                PhysicalAddress(0x1000),
                64,
                0,
            )
            .unwrap(),
        SendOutcome::Accepted {
            synchronous_completions: 0
        }
    );
    assert_eq!(
        backend
            .try_send(
                RamulatorToken(302),
                RamulatorAccessKind::Read,
                PhysicalAddress(0x1040),
                64,
                0,
            )
            .unwrap(),
        SendOutcome::Accepted {
            synchronous_completions: 0
        }
    );
    assert_eq!(
        backend
            .try_send(
                RamulatorToken(303),
                RamulatorAccessKind::Read,
                PhysicalAddress(0x1080),
                64,
                0,
            )
            .unwrap(),
        SendOutcome::Rejected
    );
    assert_eq!(backend.in_flight_count(), 2);
    assert!(backend.drain_completions().unwrap().is_empty());

    let mut accepted_retry = false;
    let mut seen = Vec::new();
    for _ in 0..4000 {
        backend.tick().unwrap();
        seen.extend(backend.drain_completions().unwrap());
        if !accepted_retry {
            match backend
                .try_send(
                    RamulatorToken(303),
                    RamulatorAccessKind::Read,
                    PhysicalAddress(0x1080),
                    64,
                    0,
                )
                .unwrap()
            {
                SendOutcome::Accepted {
                    synchronous_completions: 0,
                } => accepted_retry = true,
                SendOutcome::Accepted { .. } => panic!("unexpected synchronous read completion"),
                SendOutcome::Rejected => {}
            }
        }
        if accepted_retry && backend.is_drained() {
            break;
        }
    }

    assert!(accepted_retry);
    assert!(backend.is_drained());
    let mut tokens: Vec<u64> = seen.iter().map(|c| c.token.0).collect();
    tokens.sort_unstable();
    assert_eq!(tokens, vec![301, 302, 303]);
}

#[test]
fn absorbs_synchronous_coalesced_write_callback_and_tracks_write_forwarding() {
    let mut backend = RamulatorBackend::from_json(
        RamulatorBackend::minimal_ddr4_config_json(),
        PICOSECONDS_PER_SECOND,
    )
    .unwrap();

    assert_eq!(
        backend
            .try_send(
                RamulatorToken(401),
                RamulatorAccessKind::Write,
                PhysicalAddress(0x2000),
                64,
                0,
            )
            .unwrap(),
        SendOutcome::Accepted {
            synchronous_completions: 0
        }
    );
    assert_eq!(backend.in_flight_count(), 1);
    assert_eq!(backend.pending_completions(), 0);

    assert_eq!(
        backend
            .try_send(
                RamulatorToken(402),
                RamulatorAccessKind::Write,
                PhysicalAddress(0x2000),
                64,
                1,
            )
            .unwrap(),
        SendOutcome::Accepted {
            synchronous_completions: 1
        }
    );
    assert_eq!(backend.in_flight_count(), 2);
    assert_eq!(backend.pending_completions(), 1);

    let immediate = backend.drain_completions().unwrap();
    assert_eq!(immediate.len(), 1);
    assert_eq!(immediate[0].token, RamulatorToken(402));
    assert_eq!(immediate[0].kind, RamulatorAccessKind::Write);
    assert_eq!(immediate[0].address, PhysicalAddress(0x2000));
    assert!(immediate[0].synchronous);
    assert_eq!(backend.in_flight_count(), 1);
    assert_eq!(backend.pending_completions(), 0);

    assert_eq!(
        backend
            .try_send(
                RamulatorToken(403),
                RamulatorAccessKind::Read,
                PhysicalAddress(0x2000),
                64,
                0,
            )
            .unwrap(),
        SendOutcome::Accepted {
            synchronous_completions: 0
        }
    );
    backend.tick().unwrap();
    let after_one_tick = backend.drain_completions().unwrap();
    assert_eq!(after_one_tick.len(), 1);
    assert_eq!(after_one_tick[0].token, RamulatorToken(403));
    assert_eq!(after_one_tick[0].kind, RamulatorAccessKind::Read);
    assert!(!after_one_tick[0].synchronous);
    assert_eq!(
        after_one_tick[0].depart_cycle,
        after_one_tick[0].arrive_cycle + 1
    );

    let remaining = tick_until_drained(&mut backend, 4000);
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].token, RamulatorToken(401));
    assert_eq!(remaining[0].kind, RamulatorAccessKind::Write);
    assert!(!remaining[0].synchronous);
    assert!(backend.is_drained());
}

#[test]
fn full_write_buffer_rejects_new_address_while_coalescing_existing_address() {
    let cfg = config_with_buffer_sizes(2, 2);
    let mut backend = RamulatorBackend::from_json(&cfg, PICOSECONDS_PER_SECOND).unwrap();

    assert_eq!(
        backend
            .try_send(
                RamulatorToken(501),
                RamulatorAccessKind::Write,
                PhysicalAddress(0x3000),
                64,
                0,
            )
            .unwrap(),
        SendOutcome::Accepted {
            synchronous_completions: 0
        }
    );
    assert_eq!(
        backend
            .try_send(
                RamulatorToken(502),
                RamulatorAccessKind::Write,
                PhysicalAddress(0x3040),
                64,
                0,
            )
            .unwrap(),
        SendOutcome::Accepted {
            synchronous_completions: 0
        }
    );
    assert_eq!(
        backend
            .try_send(
                RamulatorToken(503),
                RamulatorAccessKind::Write,
                PhysicalAddress(0x3080),
                64,
                0,
            )
            .unwrap(),
        SendOutcome::Rejected
    );
    assert_eq!(backend.in_flight_count(), 2);

    assert_eq!(
        backend
            .try_send(
                RamulatorToken(504),
                RamulatorAccessKind::Write,
                PhysicalAddress(0x3000),
                64,
                1,
            )
            .unwrap(),
        SendOutcome::Accepted {
            synchronous_completions: 1
        }
    );
    let coalesced = backend.drain_completions().unwrap();
    assert_eq!(coalesced.len(), 1);
    assert_eq!(coalesced[0].token, RamulatorToken(504));
    assert!(coalesced[0].synchronous);

    let mut accepted_retry = false;
    let mut seen = coalesced;
    for _ in 0..4000 {
        backend.tick().unwrap();
        seen.extend(backend.drain_completions().unwrap());
        if !accepted_retry
            && matches!(
                backend
                    .try_send(
                        RamulatorToken(503),
                        RamulatorAccessKind::Write,
                        PhysicalAddress(0x3080),
                        64,
                        0,
                    )
                    .unwrap(),
                SendOutcome::Accepted {
                    synchronous_completions: 0
                }
            )
        {
            accepted_retry = true;
        }
        if accepted_retry && backend.is_drained() {
            break;
        }
    }
    assert!(accepted_retry);
    assert!(backend.is_drained());
    let mut tokens: Vec<u64> = seen.iter().map(|c| c.token.0).collect();
    tokens.sort_unstable();
    assert_eq!(tokens, vec![501, 502, 503, 504]);
}

#[test]
fn repeated_and_concurrent_instances_produce_identical_deterministic_traces() {
    fn run_workload(backend: &mut RamulatorBackend) -> (u64, Vec<RamulatorCompletion>) {
        let mut trace = Vec::new();
        let script = [
            (1, RamulatorAccessKind::Write, 0x4000, 64, 0),
            (2, RamulatorAccessKind::Write, 0x4000, 64, 1),
            (3, RamulatorAccessKind::Read, 0x4000, 64, 0),
            (4, RamulatorAccessKind::Read, 0x4040, 64, 0),
            (5, RamulatorAccessKind::Read, 0x100000, 64, 1),
            (6, RamulatorAccessKind::Read, 0x200000, 64, 2),
        ];
        let mut pending: Vec<_> = script.into_iter().collect();
        for _ in 0..5000 {
            let mut next_pending = Vec::new();
            for item in pending {
                let (token, kind, addr, size, ingress) = item;
                match backend
                    .try_send(
                        RamulatorToken(token),
                        kind,
                        PhysicalAddress(addr),
                        size,
                        ingress,
                    )
                    .unwrap()
                {
                    SendOutcome::Accepted { .. } => {
                        trace.extend(backend.drain_completions().unwrap());
                    }
                    SendOutcome::Rejected => next_pending.push(item),
                }
            }
            pending = next_pending;
            if pending.is_empty() && backend.is_drained() {
                break;
            }
            backend.tick().unwrap();
            trace.extend(backend.drain_completions().unwrap());
        }
        assert!(pending.is_empty());
        assert!(backend.is_drained());
        backend.finalize().unwrap();
        (backend.cycle(), trace)
    }

    let cfg = config_with_buffer_sizes(2, 2);
    let mut first = RamulatorBackend::from_json(&cfg, PICOSECONDS_PER_SECOND).unwrap();
    let mut second = RamulatorBackend::from_json(&cfg, PICOSECONDS_PER_SECOND).unwrap();

    let run1 = run_workload(&mut first);
    let run2 = run_workload(&mut second);
    drop(first);
    drop(second);

    let mut third = RamulatorBackend::from_json(&cfg, PICOSECONDS_PER_SECOND).unwrap();
    let run3 = run_workload(&mut third);

    assert_eq!(run1, run2);
    assert_eq!(run1, run3);
    assert_eq!(run1.1.len(), 6);
}
