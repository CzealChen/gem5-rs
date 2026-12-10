use gem5rs::address::PhysicalAddress;
use gem5rs::clock::Tick;
use gem5rs::memory::Fault;
use gem5rs::memory::dram::{
    Bank, BankGroup, BurstColumn, Config, ConfigError, DecodedAddress, Row,
};

const GIB: u64 = 1 << 30;
const APERTURE: u64 = 1 << 20;

fn build(start: u64, end: u64, ticks_per_second: u64) -> Result<Config, ConfigError> {
    Config::ddr4_2400_8x8(
        PhysicalAddress(start)..PhysicalAddress(end),
        ticks_per_second,
    )
}

#[test]
fn ddr4_2400_8x8_requires_exactly_representable_ticks_per_second() {
    assert!(matches!(
        build(0, APERTURE, 1_000_000_000),
        Err(ConfigError::UnrepresentableTiming { name: "tCK", .. })
    ));

    let config = build(0, APERTURE, 1_000_000_000_000)
        .expect("one-picosecond ticks represent every DDR4 timing");
    let timing = config.snapshot().timing;
    assert_eq!(timing.tck, Tick(833));
    assert_eq!(timing.t_rcd, Tick(14_160));
}

#[test]
fn command_window_is_exactly_ten_nanoseconds_without_tck_rounding() {
    let timing = build(0, APERTURE, 1_000_000_000_000)
        .unwrap()
        .snapshot()
        .timing;
    assert_eq!(timing.command_window, Tick(10_000));
    assert!(!timing.command_window.0.is_multiple_of(timing.tck.0));

    let scaled = build(0, APERTURE, 2_000_000_000_000)
        .unwrap()
        .snapshot()
        .timing;
    assert_eq!(scaled.command_window, Tick(20_000));
    assert!(!scaled.command_window.0.is_multiple_of(scaled.tck.0));
}

#[test]
fn zero_frequency_is_rejected() {
    assert!(matches!(
        build(0, APERTURE, 0),
        Err(ConfigError::ZeroTicksPerSecond)
    ));
}

#[test]
fn exact_scaled_frequency_preserves_timing_ratios() {
    let config = build(0, APERTURE, 2_000_000_000_000).unwrap();
    let timing = config.snapshot().timing;
    assert_eq!(timing.tck, Tick(1666));
    assert_eq!(timing.t_rcd, Tick(28_320));
    assert_eq!(timing.t_burst, Tick(6664));
}

#[test]
fn inverted_and_empty_apertures_are_rejected() {
    assert!(matches!(
        build(64, 0, 1_000_000_000_000),
        Err(ConfigError::InvertedAperture)
    ));
    assert!(matches!(
        build(64, 64, 1_000_000_000_000),
        Err(ConfigError::EmptyAperture)
    ));
}

#[test]
fn misaligned_base_and_length_are_rejected() {
    assert!(matches!(
        build(1, 65, 1_000_000_000_000),
        Err(ConfigError::MisalignedAperture {
            value: 1,
            alignment: 64
        })
    ));
    assert!(matches!(
        build(0, 63, 1_000_000_000_000),
        Err(ConfigError::MisalignedAperture {
            value: 63,
            alignment: 64
        })
    ));
}

#[test]
fn oversized_aperture_is_rejected() {
    assert!(matches!(
        build(0, 8 * GIB + 64, 1_000_000_000_000),
        Err(ConfigError::ApertureExceedsCapacity { bytes, capacity })
            if bytes == 8 * GIB + 64 && capacity == 8 * GIB
    ));
}

#[test]
fn high_physical_base_is_accepted() {
    let base = 1u64 << 48;
    let snapshot = build(base, base + APERTURE, 1_000_000_000_000)
        .unwrap()
        .snapshot();
    assert_eq!(snapshot.aperture_start, PhysicalAddress(base));
    assert_eq!(snapshot.aperture_end, PhysicalAddress(base + APERTURE));
}

#[test]
fn rorabacoch_decodes_relative_offset_into_typed_bank_row_and_column() {
    let base = 1u64 << 48;
    let config = build(base, base + APERTURE, 1_000_000_000_000).unwrap();

    assert_eq!(
        config.decode(PhysicalAddress(base + 63)).unwrap(),
        DecodedAddress {
            bank: Bank(0),
            bank_group: BankGroup(0),
            row: Row(0),
            column: BurstColumn(0),
            burst: PhysicalAddress(base),
            byte_in_burst: 63,
        }
    );
    assert_eq!(
        config.decode(PhysicalAddress(base + 64)).unwrap(),
        DecodedAddress {
            bank: Bank(0),
            bank_group: BankGroup(0),
            row: Row(0),
            column: BurstColumn(1),
            burst: PhysicalAddress(base + 64),
            byte_in_burst: 0,
        }
    );
    assert_eq!(
        config.decode(PhysicalAddress(base + 8_192)).unwrap(),
        DecodedAddress {
            bank: Bank(1),
            bank_group: BankGroup(1),
            row: Row(0),
            column: BurstColumn(0),
            burst: PhysicalAddress(base + 8_192),
            byte_in_burst: 0,
        }
    );
    assert_eq!(
        config.decode(PhysicalAddress(base + 32_768)).unwrap(),
        DecodedAddress {
            bank: Bank(4),
            bank_group: BankGroup(0),
            row: Row(0),
            column: BurstColumn(0),
            burst: PhysicalAddress(base + 32_768),
            byte_in_burst: 0,
        }
    );
    assert_eq!(
        config.decode(PhysicalAddress(base + 131_072)).unwrap(),
        DecodedAddress {
            bank: Bank(0),
            bank_group: BankGroup(0),
            row: Row(1),
            column: BurstColumn(0),
            burst: PhysicalAddress(base + 131_072),
            byte_in_burst: 0,
        }
    );
}

#[test]
fn decode_accepts_only_the_mapped_aperture() {
    let base = 1u64 << 48;
    let config = build(base, base + APERTURE, 1_000_000_000_000).unwrap();

    assert_eq!(
        config.decode(PhysicalAddress(base - 1)),
        Err(Fault::Unmapped)
    );
    assert_eq!(
        config.decode(PhysicalAddress(base + APERTURE)),
        Err(Fault::Unmapped)
    );
    assert!(config.decode(PhysicalAddress(base + APERTURE - 1)).is_ok());
}

#[test]
fn high_base_and_zero_base_decode_to_the_same_device_coordinates() {
    let base = 1u64 << 48;
    let zero = build(0, APERTURE, 1_000_000_000_000).unwrap();
    let high = build(base, base + APERTURE, 1_000_000_000_000).unwrap();

    for offset in [0, 63, 64, 8_192, 32_768, 131_072, APERTURE - 1] {
        let zero_decoded = zero.decode(PhysicalAddress(offset)).unwrap();
        let high_decoded = high.decode(PhysicalAddress(base + offset)).unwrap();
        assert_eq!(zero_decoded.bank, high_decoded.bank);
        assert_eq!(zero_decoded.bank_group, high_decoded.bank_group);
        assert_eq!(zero_decoded.row, high_decoded.row);
        assert_eq!(zero_decoded.column, high_decoded.column);
        assert_eq!(zero_decoded.byte_in_burst, high_decoded.byte_in_burst);
        assert_eq!(
            high_decoded.burst,
            PhysicalAddress(zero_decoded.burst.0 + base)
        );
    }
}

#[test]
fn full_capacity_aperture_exposes_preset_geometry() {
    let snapshot = build(0, 8 * GIB, 1_000_000_000_000).unwrap().snapshot();
    assert_eq!(snapshot.ticks_per_second, 1_000_000_000_000);
    assert_eq!(snapshot.geometry.channels, 1);
    assert_eq!(snapshot.geometry.ranks_per_channel, 1);
    assert_eq!(snapshot.geometry.bank_groups_per_rank, 4);
    assert_eq!(snapshot.geometry.banks_per_rank, 16);
    assert_eq!(snapshot.geometry.rows_per_bank, 65_536);
    assert_eq!(snapshot.geometry.burst_bytes, 64);
    assert_eq!(snapshot.geometry.row_buffer_bytes, 8_192);
    assert_eq!(snapshot.geometry.capacity_bytes, 8 * GIB);
}
