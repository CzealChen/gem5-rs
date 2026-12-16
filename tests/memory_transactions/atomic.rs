use super::*;
use gem5rs::memory::{AtomicKind, AtomicWidth};

#[derive(Default)]
struct ClearAfterLr;

impl Source for ClearAfterLr {
    fn request_window(&self) -> std::num::NonZeroUsize {
        std::num::NonZeroUsize::new(2).unwrap()
    }

    fn on_event(&mut self, at: u64, event: SourceEvent) -> Vec<SourceAction> {
        match event {
            SourceEvent::Wake => vec![atomic(0, 0, 0, AtomicKind::LoadReserved, 0)],
            SourceEvent::Response(response) if response.id == 0 => vec![
                SourceAction::ClearReservation,
                atomic(at + 1, 1, 0, AtomicKind::StoreConditional, 77),
            ],
            SourceEvent::Response(_) => vec![],
        }
    }
}

fn atomic(at: u64, id: u64, address: u64, kind: AtomicKind, operand: u64) -> SourceAction {
    send(
        at,
        id,
        address,
        Operation::Atomic {
            kind,
            width: AtomicWidth::Double,
            operand,
        },
    )
}

fn run(first: Vec<SourceAction>, second: Vec<SourceAction>) -> RunResult {
    let mut system = System::new(vec![0, 1]).unwrap();
    system
        .mount(Route {
            base: 0,
            target: fixed(32, 2, 2),
        })
        .unwrap();
    system
        .mount(Route {
            base: 32,
            target: fixed(32, 2, 2),
        })
        .unwrap();
    system
        .mount(Route {
            base: 128,
            target: Target::ExitMmio {
                width: 8,
                latency: 2,
            },
        })
        .unwrap();
    for (id, actions) in [first, second].into_iter().enumerate() {
        system
            .add_source(
                id,
                0,
                Probe {
                    actions,
                    ..Default::default()
                },
            )
            .unwrap();
    }
    let result = system.run(LIMITS).unwrap();
    assert_eq!(result.stop, StopReason::Idle);
    result
}

fn value(result: &RunResult, source: usize, id: u64) -> u64 {
    let Some(ResponseResult::ReadData(bytes)) = &record(result, source, id).result else {
        panic!("missing data response");
    };
    u64::from_le_bytes(bytes.as_slice().try_into().unwrap())
}

#[test]
fn simultaneous_read_modify_writes_observe_each_other_at_acceptance() {
    let result = run(
        vec![atomic(0, 0, 0, AtomicKind::Add, 3), read(5, 1, 0, 8)],
        vec![atomic(0, 0, 0, AtomicKind::Add, 5)],
    );
    for source in [0, 1] {
        let tx = record(&result, source, 0);
        assert_eq!((tx.accepted_at, tx.completed_at), (Some(0), Some(2)));
    }
    assert_eq!(
        (
            value(&result, 0, 0),
            value(&result, 1, 0),
            value(&result, 0, 1)
        ),
        (0, 3, 8)
    );
}

#[test]
fn compare_exchange_rechecks_the_entire_pte_and_only_success_invalidates() {
    let cas = |at, id, expected, replacement| {
        send(
            at,
            id,
            0,
            Operation::CompareExchange {
                expected,
                replacement,
            },
        )
    };
    let result = run(
        vec![
            atomic(0, 0, 0, AtomicKind::LoadReserved, 0),
            atomic(8, 1, 0, AtomicKind::StoreConditional, 0x103),
            atomic(12, 2, 0, AtomicKind::LoadReserved, 0),
            atomic(24, 3, 0, AtomicKind::StoreConditional, 77),
            read(28, 4, 0, 8),
        ],
        vec![
            cas(4, 0, 1, 0xc1),
            cas(16, 1, 0x103, 0x1c3),
            cas(20, 2, 0x103, 0xff),
        ],
    );
    assert_eq!(value(&result, 1, 0), 0);
    assert_eq!(value(&result, 0, 1), 0);
    assert_eq!(value(&result, 1, 1), 0x103);
    assert_eq!(value(&result, 1, 2), 0x1c3);
    assert_eq!(value(&result, 0, 3), 1);
    assert_eq!(value(&result, 0, 4), 0x1c3);
}

#[test]
fn reservations_follow_the_initiator_across_targets_and_watch_overlapping_writes() {
    use AtomicKind::{LoadReserved as Lr, StoreConditional as Sc};
    let result = run(
        vec![
            atomic(0, 0, 0, Lr, 0),
            atomic(8, 1, 0, Sc, 88),
            atomic(12, 2, 0, Lr, 0),
            atomic(20, 3, 0, Sc, 88),
            atomic(24, 4, 0, Lr, 0),
            atomic(28, 5, 32, Lr, 0),
            atomic(32, 6, 0, Sc, 99),
            atomic(36, 7, 32, Sc, 99),
            read(40, 8, 0, 8),
        ],
        vec![atomic(4, 0, 0, Sc, 77), write(16, 1, 7, &[0])],
    );
    assert_eq!(value(&result, 1, 0), 1);
    assert_eq!(value(&result, 0, 1), 0);
    for id in [3, 6, 7] {
        assert_eq!(value(&result, 0, id), 1);
    }
    assert_eq!(value(&result, 0, 8), 88);
    assert_eq!(
        result.layers["transactions"]["reservation_write_invalidations"],
        1
    );
}

#[test]
fn failed_reservations_still_check_alignment_mapping_and_mmio() {
    let result = run(
        vec![
            atomic(0, 0, 4, AtomicKind::StoreConditional, 4),
            atomic(4, 1, 80, AtomicKind::StoreConditional, 4),
            atomic(8, 2, 128, AtomicKind::Swap, 4),
            atomic(12, 3, 128, AtomicKind::LoadReserved, 0),
            send(16, 4, 128, Operation::PageTableRead),
            send(
                20,
                5,
                128,
                Operation::CompareExchange {
                    expected: 0,
                    replacement: 1,
                },
            ),
        ],
        vec![],
    );
    for (id, expected) in [
        Fault::Misaligned,
        Fault::Unmapped,
        Fault::InvalidMmioAccess,
        Fault::InvalidMmioAccess,
        Fault::InvalidMmioAccess,
        Fault::InvalidMmioAccess,
    ]
    .into_iter()
    .enumerate()
    {
        assert_eq!(
            record(&result, 0, id as u64).result,
            Some(ResponseResult::Fault(expected))
        );
    }
}

#[test]
fn clearing_a_reservation_makes_the_next_store_conditional_fail() {
    let mut system = System::new(vec![0]).unwrap();
    system
        .mount(Route {
            base: 0,
            target: fixed(32, 2, 2),
        })
        .unwrap();
    system.add_source(0, 0, ClearAfterLr).unwrap();
    let result = system.run(LIMITS).unwrap();
    assert_eq!(result.stop, StopReason::Idle);
    assert_eq!(value(&result, 0, 1), 1);
}
