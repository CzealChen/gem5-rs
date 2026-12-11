use super::reference::Reference;
use super::*;

const REFUSAL: &str = include_str!("../../../../../tools/reference/fixtures/read_capacity.json");
const AT_READY: &str =
    include_str!("../../../../../tools/reference/fixtures/read_capacity_at_ready.json");

fn verify_read_only(fixture: &str) {
    let reference: Reference =
        serde_json::from_str(fixture).expect("read-capacity reference fixture must parse");
    let settings = ControllerSettings::ddr4_2400_8x8(1_000_000_000_000).unwrap();
    let config = Config::ddr4_2400_8x8(
        PhysicalAddress(0)..PhysicalAddress(reference.aperture),
        1_000_000_000_000,
    )
    .unwrap();
    let verified = reference.verify(settings, config);
    assert!(verified.precharge.is_empty());
    assert!(verified.refresh.is_empty());
}

#[test]
fn read_capacity_refusal_retries_at_first_device_ready_and_matches_pinned_reference() {
    verify_read_only(REFUSAL);
}

#[test]
fn read_capacity_arrival_at_device_ready_is_accepted_without_retry() {
    verify_read_only(AT_READY);
}
