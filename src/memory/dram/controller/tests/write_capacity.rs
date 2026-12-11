use super::reference::{Reference, assert_write_ready_retirement};
use super::*;

const REFERENCE: &str = include_str!("../../../../../tools/reference/fixtures/write_capacity.json");

#[test]
fn write_capacity_refusal_retry_and_host_ready_match_pinned_reference() {
    let reference: Reference =
        serde_json::from_str(REFERENCE).expect("write-capacity reference fixture must parse");
    let settings = ControllerSettings::ddr4_2400_8x8(1_000_000_000_000).unwrap();
    let config = Config::ddr4_2400_8x8(
        PhysicalAddress(0)..PhysicalAddress(reference.aperture),
        1_000_000_000_000,
    )
    .unwrap();
    let verified = reference.verify(settings, config);

    assert!(verified.precharge.is_empty());
    assert!(verified.refresh.is_empty());
    assert_write_ready_retirement(&reference, &verified);
}
