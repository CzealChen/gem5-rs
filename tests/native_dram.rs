use gem5rs::address::PhysicalAddress;
use gem5rs::clock::Tick;
use gem5rs::memory::Fault;
use gem5rs::memory::dram::{
    AddressMapping, Bank, BankGroup, BurstColumn, Channel, Config, ConfigError, DecodedAddress,
    LocalRank, PagePolicy, Preset, QosPolicyConfig, QosPriority, RequestorId, Row,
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
            rank: LocalRank(0),
            channel: Channel(0),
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
            rank: LocalRank(0),
            channel: Channel(0),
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
            rank: LocalRank(0),
            channel: Channel(0),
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
            rank: LocalRank(0),
            channel: Channel(0),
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
            rank: LocalRank(0),
            channel: Channel(0),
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
fn rocora_ba_ch_places_bank_bits_below_column_bits() {
    let base = 1u64 << 48;
    let config = build(base, base + APERTURE, 1_000_000_000_000)
        .unwrap()
        .with_address_mapping(AddressMapping::RoCoRaBaCh);
    assert_eq!(
        config.decode(PhysicalAddress(base + 64)).unwrap(),
        DecodedAddress {
            rank: LocalRank(0),
            channel: Channel(0),
            bank: Bank(1),
            bank_group: BankGroup(1),
            row: Row(0),
            column: BurstColumn(0),
            burst: PhysicalAddress(base + 64),
            byte_in_burst: 0,
        }
    );
    assert_eq!(
        config.decode(PhysicalAddress(base + 1024)).unwrap(),
        DecodedAddress {
            rank: LocalRank(0),
            channel: Channel(0),
            bank: Bank(0),
            bank_group: BankGroup(0),
            row: Row(0),
            column: BurstColumn(1),
            burst: PhysicalAddress(base + 1024),
            byte_in_burst: 0,
        }
    );
    assert_eq!(
        config.decode(PhysicalAddress(base + 131_072)).unwrap(),
        DecodedAddress {
            rank: LocalRank(0),
            channel: Channel(0),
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
fn ddr4_2400_8x8_preset_matches_the_fixed_gem5_configuration() {
    let snapshot = build(0, APERTURE, 1_000_000_000_000).unwrap().snapshot();
    let timing = snapshot.timing;
    assert_eq!(timing.tck, Tick(833));
    assert_eq!(timing.t_burst, Tick(3_332));
    assert_eq!(timing.t_burst_min, Tick(3_332));
    assert_eq!(timing.t_burst_max, Tick(3_332));
    assert_eq!(timing.t_ccd_l, Tick(5_000));
    assert_eq!(timing.t_ccd_l_wr, Tick(5_000));
    assert_eq!(timing.t_rcd, Tick(14_160));
    assert_eq!(timing.t_rcd_wr, Tick(14_160));
    assert_eq!(timing.t_cl, Tick(14_160));
    assert_eq!(timing.t_cwl, Tick(14_160));
    assert_eq!(timing.t_rp, Tick(14_160));
    assert_eq!(timing.t_ras, Tick(32_000));
    assert_eq!(timing.t_rrd, Tick(3_332));
    assert_eq!(timing.t_rrd_l, Tick(4_900));
    assert_eq!(timing.t_xaw, Tick(21_000));
    assert_eq!(timing.activation_limit, 4);
    assert_eq!(timing.t_rfc, Tick(350_000));
    assert_eq!(timing.t_refi, Tick(7_800_000));
    assert_eq!(timing.t_wr, Tick(15_000));
    assert_eq!(timing.t_wtr, Tick(5_000));
    assert_eq!(timing.t_wtr_l, Tick(5_000));
    assert_eq!(timing.t_rtp, Tick(7_500));
    assert_eq!(timing.t_rtw, Tick(1_666));
    assert_eq!(timing.t_cs, Tick(1_666));
    assert_eq!(timing.t_ppd, Tick(0));
    assert_eq!(timing.t_aad, Tick(833));
    assert_eq!(timing.command_window, Tick(10_000));
    assert_eq!(snapshot.geometry.channels, 1);
    assert_eq!(snapshot.geometry.ranks_per_channel, 1);
    assert_eq!(snapshot.geometry.bank_groups_per_rank, 4);
    assert_eq!(snapshot.geometry.banks_per_rank, 16);
    assert_eq!(snapshot.geometry.rows_per_bank, 65_536);
    assert_eq!(snapshot.geometry.burst_bytes, 64);
    assert_eq!(snapshot.geometry.row_buffer_bytes, 8_192);
    assert_eq!(snapshot.geometry.capacity_bytes, 8 * GIB);
    assert_eq!(snapshot.page_policy, PagePolicy::Open);
    assert_eq!(snapshot.max_accesses_per_row, 0);
    assert_eq!(snapshot.address_mapping, AddressMapping::RoRaBaCoCh);
    assert_eq!(snapshot.preset, Preset::DDR4_2400_8x8);
    assert_eq!(timing.t_xp, Tick(6000));
    assert_eq!(timing.t_xs, Tick(340_000));
    assert!(!timing.two_cycle_activate);
}

#[test]
fn ddr5_4400_preset_matches_the_fixed_gem5_configuration() {
    let snapshot = Config::from_preset(
        Preset::DDR5_4400_4x8,
        PhysicalAddress(0)..PhysicalAddress(APERTURE),
        1_000_000_000_000,
    )
    .unwrap()
    .snapshot();
    let timing = snapshot.timing;
    assert_eq!(snapshot.preset, Preset::DDR5_4400_4x8);
    assert_eq!(timing.tck, Tick(454));
    assert_eq!(timing.t_burst, Tick(3_632));
    assert_eq!(timing.t_ccd_l, Tick(5_000));
    assert_eq!(timing.t_rcd, Tick(14_545));
    assert_eq!(timing.t_rcd_wr, Tick(14_545));
    assert_eq!(timing.t_cl, Tick(14_545));
    assert_eq!(timing.t_cwl, Tick(13_637));
    assert_eq!(timing.t_rp, Tick(14_545));
    assert_eq!(timing.t_ras, Tick(32_000));
    assert_eq!(timing.t_rrd, Tick(3_632));
    assert_eq!(timing.t_rrd_l, Tick(5_000));
    assert_eq!(timing.t_xaw, Tick(14_545));
    assert_eq!(timing.t_rfc, Tick(295_000));
    assert_eq!(timing.t_refi, Tick(3_900_000));
    assert_eq!(timing.t_wr, Tick(30_000));
    assert_eq!(timing.t_wtr, Tick(16_137));
    assert_eq!(timing.t_wtr_l, Tick(23_637));
    assert_eq!(timing.t_rtp, Tick(7_500));
    assert_eq!(timing.t_rtw, Tick(2_497));
    assert_eq!(timing.t_cs, Tick(1_000));
    assert_eq!(timing.t_ppd, Tick(908));
    assert_eq!(timing.t_aad, Tick(454));
    assert_eq!(timing.t_xp, Tick(7_500));
    assert_eq!(timing.t_xs, Tick(295_000));
    assert!(!timing.two_cycle_activate);
    assert_eq!(snapshot.geometry.channels, 1);
    assert_eq!(snapshot.geometry.ranks_per_channel, 1);
    assert_eq!(snapshot.geometry.bank_groups_per_rank, 8);
    assert_eq!(snapshot.geometry.banks_per_rank, 32);
    assert_eq!(snapshot.geometry.rows_per_bank, 65_536);
    assert_eq!(snapshot.geometry.burst_bytes, 64);
    assert_eq!(snapshot.geometry.row_buffer_bytes, 1_024);
    assert_eq!(snapshot.geometry.capacity_bytes, 2 * GIB);
    assert_eq!(snapshot.page_policy, PagePolicy::CloseAdaptive);
    assert_eq!(snapshot.max_accesses_per_row, 16);
    assert_eq!(snapshot.address_mapping, AddressMapping::RoRaBaCoCh);
}

#[test]
fn hbm_presets_match_the_fixed_gem5_configuration() {
    let hbm1 = Config::from_preset(
        Preset::HBM_1000_4H_1x128,
        PhysicalAddress(0)..PhysicalAddress(APERTURE),
        1_000_000_000_000,
    )
    .unwrap()
    .snapshot();
    assert_eq!(hbm1.timing.tck, Tick(2000));
    assert_eq!(hbm1.timing.t_rcd, Tick(15_000));
    assert_eq!(hbm1.timing.t_rcd_wr, Tick(15_000));
    assert_eq!(hbm1.timing.t_ccd_l, Tick(0));
    assert_eq!(hbm1.timing.t_rrd_l, Tick(0));
    assert_eq!(hbm1.timing.t_aad, Tick(2000));
    assert_eq!(hbm1.timing.t_xp, Tick(8000));
    assert_eq!(hbm1.timing.t_xs, Tick(168_000));
    assert!(!hbm1.timing.two_cycle_activate);
    assert_eq!(hbm1.geometry.bank_groups_per_rank, 0);
    assert_eq!(hbm1.geometry.banks_per_rank, 8);
    assert_eq!(hbm1.geometry.burst_bytes, 64);
    assert_eq!(hbm1.geometry.row_buffer_bytes, 2048);
    assert_eq!(hbm1.geometry.capacity_bytes, 128 << 20);
    assert_eq!(hbm1.geometry.rows_per_bank, 8192);
    assert_eq!(hbm1.page_policy, PagePolicy::OpenAdaptive);
    assert_eq!(hbm1.max_accesses_per_row, 16);

    let hbm1_pc = Config::from_preset(
        Preset::HBM_1000_4H_1x64,
        PhysicalAddress(0)..PhysicalAddress(APERTURE),
        1_000_000_000_000,
    )
    .unwrap()
    .snapshot();
    assert_eq!(hbm1_pc.timing.t_rfc, Tick(260_000));
    assert_eq!(hbm1_pc.timing.t_cs, Tick(2000));
    assert_eq!(hbm1_pc.timing.t_xp, Tick(10_000));
    assert_eq!(hbm1_pc.timing.t_xs, Tick(65_000));
    assert_eq!(hbm1_pc.geometry.bank_groups_per_rank, 0);
    assert_eq!(hbm1_pc.geometry.banks_per_rank, 16);
    assert_eq!(hbm1_pc.geometry.burst_bytes, 32);
    assert_eq!(hbm1_pc.geometry.row_buffer_bytes, 1024);
    assert_eq!(hbm1_pc.geometry.capacity_bytes, 256 << 20);
    assert_eq!(hbm1_pc.geometry.rows_per_bank, 16_384);

    let hbm2 = Config::from_preset(
        Preset::HBM_2000_4H_1x64,
        PhysicalAddress(0)..PhysicalAddress(APERTURE),
        1_000_000_000_000,
    )
    .unwrap()
    .snapshot();
    assert_eq!(hbm2.timing.tck, Tick(1000));
    assert_eq!(hbm2.timing.t_rcd, Tick(12_000));
    assert_eq!(hbm2.timing.t_rcd_wr, Tick(6000));
    assert_eq!(hbm2.timing.t_ccd_l, Tick(3000));
    assert_eq!(hbm2.timing.t_rtw, Tick(18_000));
    assert_eq!(hbm2.timing.t_aad, Tick(1000));
    assert!(hbm2.timing.two_cycle_activate);
    assert_eq!(hbm2.geometry.bank_groups_per_rank, 4);
    assert_eq!(hbm2.geometry.banks_per_rank, 16);
    assert_eq!(hbm2.page_policy, PagePolicy::CloseAdaptive);

    let hbm3 = Config::from_preset(
        Preset::HBM_6400_8H_1x64,
        PhysicalAddress(0)..PhysicalAddress(APERTURE),
        1_000_000_000_000,
    )
    .unwrap()
    .snapshot();
    assert_eq!(hbm3.timing.tck, Tick(625));
    assert_eq!(hbm3.timing.t_burst, Tick(2500));
    assert_eq!(hbm3.timing.t_ccd_l, Tick(2500));
    assert_eq!(hbm3.timing.t_rcd, Tick(14_000));
    assert_eq!(hbm3.timing.t_rcd_wr, Tick(8000));
    assert_eq!(hbm3.timing.t_xp, Tick(4000));
    assert_eq!(hbm3.timing.t_xs, Tick(360_000));
    assert!(hbm3.timing.two_cycle_activate);
    assert_eq!(hbm3.geometry.burst_bytes, 64);
    assert_eq!(hbm3.geometry.capacity_bytes, 512 << 20);
    assert_eq!(hbm3.geometry.rows_per_bank, 32_768);

    let hbm3e = Config::from_preset(
        Preset::HBM_9600_8H_1x64,
        PhysicalAddress(0)..PhysicalAddress(APERTURE),
        1_000_000_000_000,
    )
    .unwrap()
    .snapshot();
    assert_eq!(hbm3e.timing.tck, Tick(417));
    assert_eq!(hbm3e.timing.t_burst, Tick(1670));
    assert_eq!(hbm3e.timing.t_xp, Tick(3000));
    assert_eq!(hbm3e.timing.t_xs, Tick(360_000));
    assert!(hbm3e.timing.two_cycle_activate);
    assert_eq!(hbm3e.geometry.burst_bytes, 64);
    assert_eq!(hbm3e.geometry.rows_per_bank, 32_768);
}

#[test]
fn ranks_decode_rank_bits_and_scale_capacity() {
    let base = build(0, APERTURE, 1_000_000_000_000).unwrap();
    assert_eq!(
        base.clone().with_ranks(0).err(),
        Some(ConfigError::InvalidRanks { ranks: 0 })
    );
    assert_eq!(
        base.clone().with_ranks(3).err(),
        Some(ConfigError::InvalidRanks { ranks: 3 })
    );

    let config = base.clone().with_ranks(2).unwrap();
    let snapshot = config.snapshot();
    assert_eq!(snapshot.geometry.ranks_per_channel, 2);
    assert_eq!(snapshot.geometry.capacity_bytes, 16 * GIB);
    assert_eq!(snapshot.geometry.rows_per_bank, 65_536);

    let offset = |burst: u64| PhysicalAddress(burst * snapshot.geometry.burst_bytes);
    let columns = snapshot.geometry.row_buffer_bytes / snapshot.geometry.burst_bytes;
    let rank1 = config.decode(offset(16 * columns)).unwrap();
    assert_eq!(rank1.rank, LocalRank(1));
    assert_eq!(rank1.bank, Bank(16));
    assert_eq!(rank1.bank_group, BankGroup(0));
    assert_eq!(rank1.row, Row(0));
    assert_eq!(rank1.column, BurstColumn(0));

    let rank1_bank1 = config.decode(offset(17 * columns)).unwrap();
    assert_eq!(rank1_bank1.rank, LocalRank(1));
    assert_eq!(rank1_bank1.bank, Bank(17));
    assert_eq!(rank1_bank1.bank_group, BankGroup(1));

    let row1 = config.decode(offset(32 * columns)).unwrap();
    assert_eq!(row1.rank, LocalRank(0));
    assert_eq!(row1.bank, Bank(0));
    assert_eq!(row1.row, Row(1));

    let roco = base
        .with_ranks(2)
        .unwrap()
        .with_address_mapping(AddressMapping::RoCoRaBaCh);
    let roco_rank1 = roco.decode(offset(16)).unwrap();
    assert_eq!(roco_rank1.rank, LocalRank(1));
    assert_eq!(roco_rank1.bank, Bank(16));
    assert_eq!(roco_rank1.row, Row(0));
    assert_eq!(roco_rank1.column, BurstColumn(0));
}

#[test]
fn qos_priorities_require_a_positive_count_and_round_trip() {
    let base = build(0, APERTURE, 1_000_000_000_000).unwrap();
    assert_eq!(
        base.clone().with_qos_priorities(0).err(),
        Some(ConfigError::ZeroQosPriorities)
    );
    assert_eq!(
        base.with_qos_priorities(2)
            .unwrap()
            .snapshot()
            .qos_priorities,
        2
    );
}

#[test]
fn qos_policy_config_validates_priorities_weights_and_requestor_count() {
    let base = build(0, APERTURE, 1_000_000_000_000)
        .unwrap()
        .with_qos_priorities(2)
        .unwrap();
    let invalid_priority = base
        .clone()
        .with_qos_policy(QosPolicyConfig::FixedPriority {
            default_priority: QosPriority(0),
            requestor_priorities: vec![(RequestorId(1), QosPriority(2))],
        });
    assert!(matches!(
        invalid_priority,
        Err(ConfigError::InvalidQosPolicy { .. })
    ));
    assert!(matches!(
        base.clone()
            .with_qos_policy(QosPolicyConfig::ProportionalFair {
                weight: 1.5,
                requestor_scores: vec![(RequestorId(0), 0.0)],
            }),
        Err(ConfigError::InvalidQosPolicy { .. })
    ));
    assert!(matches!(
        base.clone()
            .with_qos_policy(QosPolicyConfig::ProportionalFair {
                weight: 0.5,
                requestor_scores: vec![
                    (RequestorId(0), 0.0),
                    (RequestorId(1), 0.0),
                    (RequestorId(2), 0.0),
                ],
            }),
        Err(ConfigError::InvalidQosPolicy { .. })
    ));
    let policy = QosPolicyConfig::FixedPriority {
        default_priority: QosPriority(0),
        requestor_priorities: vec![(RequestorId(1), QosPriority(1))],
    };
    assert_eq!(
        base.with_qos_policy(policy.clone())
            .unwrap()
            .snapshot()
            .qos_policy,
        policy
    );
}

#[test]
fn channels_decode_channel_bits_and_scale_capacity() {
    let base = build(0, APERTURE, 1_000_000_000_000).unwrap();
    assert_eq!(
        base.clone().with_channels(0).err(),
        Some(ConfigError::ZeroChannels)
    );
    let config = base.with_channels(2).unwrap();
    let snapshot = config.snapshot();
    assert_eq!(snapshot.geometry.channels, 2);
    assert_eq!(snapshot.geometry.capacity_bytes, 16 * GIB);
    assert_eq!(snapshot.geometry.rows_per_bank, 65_536);

    let columns = snapshot.geometry.row_buffer_bytes / snapshot.geometry.burst_bytes;
    let offset = |burst: u64| PhysicalAddress(burst * snapshot.geometry.burst_bytes);
    let channel1 = config.decode(offset(16 * columns)).unwrap();
    assert_eq!(channel1.channel, Channel(1));
    assert_eq!(channel1.rank, LocalRank(0));
    assert_eq!(channel1.bank, Bank(16));
    assert_eq!(channel1.row, Row(0));

    let roco = config
        .clone()
        .with_address_mapping(AddressMapping::RoCoRaBaCh);
    let roco_channel1 = roco.decode(offset(16 * columns)).unwrap();
    assert_eq!(roco_channel1.channel, Channel(1));
    assert_eq!(roco_channel1.bank, Bank(16));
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
