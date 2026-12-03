use super::*;
use gem5rs::memory::{AtomicKind, AtomicWidth};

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
        .add_route(Route {
            base: 0,
            target: fixed(32, 2, 2),
        })
        .unwrap();
    system
        .add_route(Route {
            base: 32,
            target: fixed(32, 2, 2),
        })
        .unwrap();
    system
        .add_route(Route {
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
fn simultaneous_read_modify_writes_observe_each_other_at_service_completion() {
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
        ],
        vec![],
    );
    for (id, expected) in [
        Fault::Misaligned,
        Fault::Unmapped,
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
