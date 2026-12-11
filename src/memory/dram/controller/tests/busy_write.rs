use super::reference::{Operation, Reference};
use super::*;

use std::collections::HashMap;

const REFERENCE: &str = include_str!("../../../../../tools/reference/fixtures/busy_write.json");

#[test]
fn busy_write_across_refresh_matches_pinned_reference() {
    let reference: Reference =
        serde_json::from_str(REFERENCE).expect("busy-write reference fixture must parse");
    let settings = ControllerSettings::ddr4_2400_8x8(1_000_000_000_000).unwrap();
    let config = Config::ddr4_2400_8x8(
        PhysicalAddress(0)..PhysicalAddress(reference.aperture),
        1_000_000_000_000,
    )
    .unwrap();
    let verified = reference.verify(settings, config);

    let expected_precharge: Vec<u64> = reference
        .refreshes
        .iter()
        .map(|refresh| refresh.precharge_at)
        .collect();
    assert_eq!(verified.precharge, expected_precharge);
    let expected_refresh: Vec<u64> = reference
        .refreshes
        .iter()
        .map(|refresh| refresh.refresh_at)
        .collect();
    assert_eq!(verified.refresh, expected_refresh);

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
