use crate::address::PhysicalAddress;
use crate::clock::{PicosecondTickError, Tick, ticks_from_picoseconds};
use crate::memory::Fault;
use std::ops::Range;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Timing {
    pub tck: Tick,
    pub t_burst: Tick,
    pub t_burst_min: Tick,
    pub t_burst_max: Tick,
    pub t_ccd_l: Tick,
    pub t_ccd_l_wr: Tick,
    pub t_rcd: Tick,
    pub t_rcd_wr: Tick,
    pub t_cl: Tick,
    pub t_cwl: Tick,
    pub t_rp: Tick,
    pub t_ras: Tick,
    pub t_rrd: Tick,
    pub t_rrd_l: Tick,
    pub t_xaw: Tick,
    pub activation_limit: u32,
    pub t_rfc: Tick,
    pub t_refi: Tick,
    pub t_wr: Tick,
    pub t_wtr: Tick,
    pub t_wtr_l: Tick,
    pub t_rtp: Tick,
    pub t_rtw: Tick,
    pub t_cs: Tick,
    pub t_ppd: Tick,
    pub t_aad: Tick,
    pub command_window: Tick,
    pub t_xp: Tick,
    pub t_xs: Tick,
    pub two_cycle_activate: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PowerSpec {
    pub voltage_mv: [u64; 2],
    pub idd0_ma: [u64; 2],
    pub idd2n_ma: [u64; 2],
    pub idd3n_ma: [u64; 2],
    pub idd4r_ma: [u64; 2],
    pub idd4w_ma: [u64; 2],
    pub idd5_ma: [u64; 2],
    pub idd6_ma: [u64; 2],
    pub idd2p_ma: [u64; 2],
    pub idd3p_ma: [u64; 2],
}

#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum QosPolicyConfig {
    #[default]
    RequestPriority,
    FixedPriority {
        default_priority: QosPriority,
        requestor_priorities: Vec<(RequestorId, QosPriority)>,
    },
    ProportionalFair {
        weight: f64,
        requestor_scores: Vec<(RequestorId, f64)>,
    },
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum QosPolicyState {
    RequestPriority,
    FixedPriority {
        default_priority: QosPriority,
        requestor_priorities: Vec<(RequestorId, QosPriority)>,
    },
    ProportionalFair {
        weight: f64,
        requestor_scores: Vec<(RequestorId, f64)>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
pub struct Geometry {
    pub channels: u32,
    pub ranks_per_channel: u32,
    pub bank_groups_per_rank: u32,
    pub banks_per_rank: u32,
    pub rows_per_bank: u64,
    pub burst_bytes: u64,
    pub row_buffer_bytes: u64,
    pub capacity_bytes: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PagePolicy {
    #[default]
    Open,
    OpenAdaptive,
    Close,
    CloseAdaptive,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum AddressMapping {
    #[default]
    #[serde(rename = "RoRaBaCoCh")]
    RoRaBaCoCh,
    #[serde(rename = "RoRaBaChCo")]
    RoRaBaChCo,
    #[serde(rename = "RoCoRaBaCh")]
    RoCoRaBaCh,
}

#[allow(non_camel_case_types)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Preset {
    #[default]
    DDR4_2400_8x8,
    DDR5_4400_4x8,
    DDR5_6400_4x8,
    DDR5_8400_4x8,
    HBM_1000_4H_1x128,
    HBM_1000_4H_1x64,
    HBM_2000_4H_1x64,
    HBM_6400_8H_1x64,
    HBM_9600_8H_1x64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Bank(pub u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LocalRank(pub u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RankSlot(pub u32);

impl RankSlot {
    pub fn index(self) -> usize {
        self.0 as usize
    }
}

#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
#[serde(transparent)]
pub struct RequestorId(pub u64);

#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
#[serde(transparent)]
pub struct QosPriority(pub u8);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Channel(pub u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BankGroup(pub u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Row(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BurstColumn(pub u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DecodedAddress {
    pub rank: LocalRank,
    pub channel: Channel,
    pub bank: Bank,
    pub bank_group: BankGroup,
    pub row: Row,
    pub column: BurstColumn,
    pub burst: PhysicalAddress,
    pub byte_in_burst: u32,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct Snapshot {
    pub aperture_start: PhysicalAddress,
    pub aperture_end: PhysicalAddress,
    pub ticks_per_second: u64,
    pub preset: Preset,
    pub timing: Timing,
    pub power: PowerSpec,
    pub geometry: Geometry,
    pub page_policy: PagePolicy,
    pub max_accesses_per_row: u32,
    pub address_mapping: AddressMapping,
    pub enable_dram_powerdown: bool,
    pub qos_priorities: u32,
    pub qos_policy: QosPolicyConfig,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConfigError {
    ZeroTicksPerSecond,
    UnrepresentableTiming {
        name: &'static str,
        picoseconds: u64,
        ticks_per_second: u64,
    },
    EmptyAperture,
    InvertedAperture,
    MisalignedAperture {
        value: u64,
        alignment: u64,
    },
    ApertureExceedsCapacity {
        bytes: u64,
        capacity: u64,
    },
    CommandWindowHasNoSlots {
        command_window: Tick,
        tck: Tick,
    },
    InvalidRanks {
        ranks: u32,
    },
    ZeroQosPriorities,
    ZeroChannels,
    InvalidQosPolicy {
        reason: &'static str,
    },
}

impl std::fmt::Display for ConfigError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ZeroTicksPerSecond => write!(formatter, "ticks_per_second must be positive"),
            Self::UnrepresentableTiming {
                name,
                picoseconds,
                ticks_per_second,
            } => write!(
                formatter,
                "{name} ({picoseconds} ps) is not representable at {ticks_per_second} ticks/s"
            ),
            Self::EmptyAperture => write!(formatter, "aperture must be nonempty"),
            Self::InvertedAperture => write!(formatter, "aperture end must not precede start"),
            Self::MisalignedAperture { value, alignment } => {
                write!(
                    formatter,
                    "aperture value {value:#x} is not {alignment}-byte aligned"
                )
            }
            Self::ApertureExceedsCapacity { bytes, capacity } => write!(
                formatter,
                "aperture of {bytes} bytes exceeds the {capacity}-byte capacity"
            ),
            Self::CommandWindowHasNoSlots {
                command_window,
                tck,
            } => write!(
                formatter,
                "command window of {command_window} ticks has no slot at tCK {tck}"
            ),
            Self::InvalidRanks { ranks } => write!(
                formatter,
                "ranks per channel {ranks} must be a nonzero power of two"
            ),
            Self::ZeroQosPriorities => write!(formatter, "qos_priorities must be positive"),
            Self::ZeroChannels => write!(formatter, "channels must be positive"),
            Self::InvalidQosPolicy { reason } => write!(formatter, "invalid QoS policy: {reason}"),
        }
    }
}

impl std::error::Error for ConfigError {}

fn validate_qos_policy(policy: &QosPolicyConfig, qos_priorities: u32) -> Result<(), ConfigError> {
    let max_priority = u8::try_from(qos_priorities.saturating_sub(1)).unwrap_or(u8::MAX);
    let invalid = |reason| ConfigError::InvalidQosPolicy { reason };
    match policy {
        QosPolicyConfig::RequestPriority => Ok(()),
        QosPolicyConfig::FixedPriority {
            default_priority,
            requestor_priorities,
        } => {
            if default_priority.0 > max_priority
                || requestor_priorities
                    .iter()
                    .any(|(_, priority)| priority.0 > max_priority)
            {
                return Err(invalid("priority exceeds qos_priorities"));
            }
            Ok(())
        }
        QosPolicyConfig::ProportionalFair {
            weight,
            requestor_scores,
        } => {
            if !weight.is_finite() || !(0.0..=1.0).contains(weight) {
                return Err(invalid("proportional-fair weight must be within 0..1"));
            }
            if requestor_scores.len() > qos_priorities as usize {
                return Err(invalid("requestor count exceeds qos_priorities"));
            }
            if requestor_scores.iter().any(|(_, score)| !score.is_finite()) {
                return Err(invalid("requestor scores must be finite"));
            }
            Ok(())
        }
    }
}

#[derive(Clone, Debug)]
pub struct Config(Box<Snapshot>);

fn geometry(params: GeometryParams, ranks_per_channel: u32, channels: u32) -> Geometry {
    let GeometryParams {
        bank_groups_per_rank,
        banks_per_rank,
        devices_per_rank,
        device_bus_width_bits,
        burst_length,
        device_row_buffer_bytes,
        device_size_bytes,
    } = params;
    let burst_bytes = devices_per_rank * burst_length * device_bus_width_bits / 8;
    let row_buffer_bytes = devices_per_rank * device_row_buffer_bytes;
    let channel_capacity = device_size_bytes * devices_per_rank * u64::from(ranks_per_channel);
    let capacity_bytes = channel_capacity * u64::from(channels);
    let rows_per_bank = channel_capacity
        / (row_buffer_bytes * u64::from(banks_per_rank) * u64::from(ranks_per_channel));
    Geometry {
        channels,
        ranks_per_channel,
        bank_groups_per_rank,
        banks_per_rank,
        rows_per_bank,
        burst_bytes,
        row_buffer_bytes,
        capacity_bytes,
    }
}

#[derive(Clone, Copy)]
struct GeometryParams {
    bank_groups_per_rank: u32,
    banks_per_rank: u32,
    devices_per_rank: u64,
    device_bus_width_bits: u64,
    burst_length: u64,
    device_row_buffer_bytes: u64,
    device_size_bytes: u64,
}

impl Config {
    pub fn ddr4_2400_8x8(
        aperture: Range<PhysicalAddress>,
        ticks_per_second: u64,
    ) -> Result<Self, ConfigError> {
        Self::from_preset(Preset::DDR4_2400_8x8, aperture, ticks_per_second)
    }

    pub fn from_preset(
        preset: Preset,
        aperture: Range<PhysicalAddress>,
        ticks_per_second: u64,
    ) -> Result<Self, ConfigError> {
        let spec = preset.spec();
        let geometry = spec.geometry(1, 1);
        let bytes = aperture
            .end
            .0
            .checked_sub(aperture.start.0)
            .ok_or(ConfigError::InvertedAperture)?;
        if bytes == 0 {
            return Err(ConfigError::EmptyAperture);
        }
        if !aperture.start.0.is_multiple_of(geometry.burst_bytes) {
            return Err(ConfigError::MisalignedAperture {
                value: aperture.start.0,
                alignment: geometry.burst_bytes,
            });
        }
        if !bytes.is_multiple_of(geometry.burst_bytes) {
            return Err(ConfigError::MisalignedAperture {
                value: bytes,
                alignment: geometry.burst_bytes,
            });
        }
        if bytes > geometry.capacity_bytes {
            return Err(ConfigError::ApertureExceedsCapacity {
                bytes,
                capacity: geometry.capacity_bytes,
            });
        }
        let timing = spec.timing(ticks_per_second)?;
        Ok(Self(Box::new(Snapshot {
            aperture_start: aperture.start,
            aperture_end: aperture.end,
            ticks_per_second,
            preset,
            timing,
            power: spec.power,
            geometry,
            page_policy: spec.page_policy,
            max_accesses_per_row: spec.max_accesses_per_row,
            address_mapping: AddressMapping::RoRaBaCoCh,
            enable_dram_powerdown: false,
            qos_priorities: 1,
            qos_policy: QosPolicyConfig::RequestPriority,
        })))
    }

    pub fn with_ranks(mut self, ranks: u32) -> Result<Self, ConfigError> {
        if ranks == 0 || !ranks.is_power_of_two() {
            return Err(ConfigError::InvalidRanks { ranks });
        }
        let geometry = self
            .0
            .preset
            .spec()
            .geometry(ranks, self.0.geometry.channels);
        let bytes = self.0.aperture_end.0 - self.0.aperture_start.0;
        if bytes > geometry.capacity_bytes {
            return Err(ConfigError::ApertureExceedsCapacity {
                bytes,
                capacity: geometry.capacity_bytes,
            });
        }
        self.0.geometry = geometry;
        Ok(self)
    }
    pub fn with_channels(mut self, channels: u32) -> Result<Self, ConfigError> {
        if channels == 0 {
            return Err(ConfigError::ZeroChannels);
        }
        let geometry = self
            .0
            .preset
            .spec()
            .geometry(self.0.geometry.ranks_per_channel, channels);
        let bytes = self.0.aperture_end.0 - self.0.aperture_start.0;
        if bytes > geometry.capacity_bytes {
            return Err(ConfigError::ApertureExceedsCapacity {
                bytes,
                capacity: geometry.capacity_bytes,
            });
        }
        self.0.geometry = geometry;
        Ok(self)
    }
    pub fn with_address_mapping(mut self, address_mapping: AddressMapping) -> Self {
        self.0.address_mapping = address_mapping;
        self
    }

    pub fn with_page_policy(mut self, page_policy: PagePolicy, max_accesses_per_row: u32) -> Self {
        self.0.page_policy = page_policy;
        self.0.max_accesses_per_row = max_accesses_per_row;
        self
    }

    pub fn with_powerdown(mut self, enable_dram_powerdown: bool) -> Self {
        self.0.enable_dram_powerdown = enable_dram_powerdown;
        self
    }

    pub fn with_qos_priorities(mut self, qos_priorities: u32) -> Result<Self, ConfigError> {
        if qos_priorities == 0 {
            return Err(ConfigError::ZeroQosPriorities);
        }
        validate_qos_policy(&self.0.qos_policy, qos_priorities)?;
        self.0.qos_priorities = qos_priorities;
        Ok(self)
    }

    pub fn with_qos_policy(mut self, qos_policy: QosPolicyConfig) -> Result<Self, ConfigError> {
        validate_qos_policy(&qos_policy, self.0.qos_priorities)?;
        self.0.qos_policy = qos_policy;
        Ok(self)
    }

    pub fn snapshot(&self) -> Snapshot {
        self.0.as_ref().clone()
    }

    pub fn decode(&self, address: PhysicalAddress) -> Result<DecodedAddress, Fault> {
        let config = &self.0;
        if address.0 < config.aperture_start.0 || address.0 >= config.aperture_end.0 {
            return Err(Fault::Unmapped);
        }
        let offset = address.0 - config.aperture_start.0;
        let byte_in_burst = offset % config.geometry.burst_bytes;
        let burst_index = offset / config.geometry.burst_bytes;
        let columns_per_row = config.geometry.row_buffer_bytes / config.geometry.burst_bytes;
        let banks = u64::from(config.geometry.banks_per_rank);
        let ranks = u64::from(config.geometry.ranks_per_channel);
        let channels = u64::from(config.geometry.channels);
        let (column, bank, rank, channel, row) = match config.address_mapping {
            AddressMapping::RoRaBaCoCh | AddressMapping::RoRaBaChCo => {
                let bank_index = burst_index / columns_per_row;
                (
                    burst_index % columns_per_row,
                    bank_index % banks,
                    (bank_index / banks) % ranks,
                    (bank_index / (banks * ranks)) % channels,
                    bank_index / (banks * ranks * channels),
                )
            }
            AddressMapping::RoCoRaBaCh => {
                let after_bank = burst_index / banks;
                let after_rank = after_bank / ranks;
                (
                    after_rank % columns_per_row,
                    burst_index % banks,
                    after_bank % ranks,
                    (after_rank / columns_per_row) % channels,
                    (after_rank / columns_per_row) / channels,
                )
            }
        };
        let groups = u64::from(config.geometry.bank_groups_per_rank);
        let bank_group = if groups == 0 { bank } else { bank % groups };
        let bank = (channel * ranks + rank) * banks + bank;
        let to_u32 = |value: u64| u32::try_from(value).map_err(|_| Fault::AddressOverflow);
        Ok(DecodedAddress {
            rank: LocalRank(to_u32(rank)?),
            channel: Channel(to_u32(channel)?),
            bank: Bank(to_u32(bank)?),
            bank_group: BankGroup(to_u32(bank_group)?),
            row: Row(row),
            column: BurstColumn(to_u32(column)?),
            burst: PhysicalAddress(address.0 - byte_in_burst),
            byte_in_burst: to_u32(byte_in_burst)?,
        })
    }
}

#[derive(Clone, Copy)]
struct TimingPicos {
    tck: u64,
    t_burst: u64,
    t_ccd_l: u64,
    t_rcd: u64,
    t_rcd_wr: u64,
    t_cl: u64,
    t_cwl: u64,
    t_rp: u64,
    t_ras: u64,
    t_rrd: u64,
    t_rrd_l: u64,
    t_xaw: u64,
    activation_limit: u32,
    t_rfc: u64,
    t_refi: u64,
    t_wr: u64,
    t_wtr: u64,
    t_wtr_l: u64,
    t_rtp: u64,
    t_rtw: u64,
    t_cs: u64,
    t_ppd: u64,
    t_aad: u64,
    command_window: u64,
    t_xp: u64,
    t_xs: u64,
    two_cycle_activate: bool,
}

const DDR4_GEOMETRY: GeometryParams = GeometryParams {
    bank_groups_per_rank: 4,
    banks_per_rank: 16,
    devices_per_rank: 8,
    device_bus_width_bits: 8,
    burst_length: 8,
    device_row_buffer_bytes: 1 << 10,
    device_size_bytes: 1 << 30,
};
const DDR5_GEOMETRY: GeometryParams = GeometryParams {
    bank_groups_per_rank: 8,
    banks_per_rank: 32,
    devices_per_rank: 4,
    device_bus_width_bits: 8,
    burst_length: 16,
    device_row_buffer_bytes: 256,
    device_size_bytes: 512 << 20,
};
const HBM_1000_4H_1X128_GEOMETRY: GeometryParams = GeometryParams {
    bank_groups_per_rank: 0,
    banks_per_rank: 8,
    devices_per_rank: 1,
    device_bus_width_bits: 128,
    burst_length: 4,
    device_row_buffer_bytes: 2048,
    device_size_bytes: 128 << 20,
};
const HBM_1000_4H_1X64_GEOMETRY: GeometryParams = GeometryParams {
    bank_groups_per_rank: 0,
    banks_per_rank: 16,
    devices_per_rank: 1,
    device_bus_width_bits: 64,
    burst_length: 4,
    device_row_buffer_bytes: 1024,
    device_size_bytes: 256 << 20,
};
const HBM_2000_4H_1X64_GEOMETRY: GeometryParams = GeometryParams {
    bank_groups_per_rank: 4,
    banks_per_rank: 16,
    devices_per_rank: 1,
    device_bus_width_bits: 64,
    burst_length: 4,
    device_row_buffer_bytes: 1024,
    device_size_bytes: 256 << 20,
};
const HBM_8H_1X64_GEOMETRY: GeometryParams = GeometryParams {
    bank_groups_per_rank: 4,
    banks_per_rank: 16,
    devices_per_rank: 1,
    device_bus_width_bits: 64,
    burst_length: 8,
    device_row_buffer_bytes: 1024,
    device_size_bytes: 512 << 20,
};

const DDR4_POWER: PowerSpec = PowerSpec {
    voltage_mv: [1200, 2500],
    idd0_ma: [43, 3],
    idd2n_ma: [34, 0],
    idd3n_ma: [38, 3],
    idd4r_ma: [110, 0],
    idd4w_ma: [103, 0],
    idd5_ma: [250, 0],
    idd6_ma: [30, 0],
    idd2p_ma: [25, 0],
    idd3p_ma: [32, 0],
};
const DDR5_POWER: PowerSpec = PowerSpec {
    voltage_mv: [1100, 0],
    idd0_ma: [122, 0],
    idd2n_ma: [92, 0],
    idd3n_ma: [142, 0],
    idd4r_ma: [530, 0],
    idd4w_ma: [479, 0],
    idd5_ma: [277, 0],
    idd6_ma: [102, 0],
    idd2p_ma: [88, 0],
    idd3p_ma: [140, 0],
};
const HBM_POWER: PowerSpec = PowerSpec {
    voltage_mv: [0, 0],
    idd0_ma: [0, 0],
    idd2n_ma: [0, 0],
    idd3n_ma: [0, 0],
    idd4r_ma: [0, 0],
    idd4w_ma: [0, 0],
    idd5_ma: [0, 0],
    idd6_ma: [0, 0],
    idd2p_ma: [0, 0],
    idd3p_ma: [0, 0],
};

#[derive(Clone, Copy)]
struct PresetSpec {
    geometry: GeometryParams,
    page_policy: PagePolicy,
    max_accesses_per_row: u32,
    power: PowerSpec,
    timing: TimingPicos,
}

impl Preset {
    fn spec(self) -> PresetSpec {
        match self {
            Self::DDR4_2400_8x8 => PresetSpec {
                geometry: DDR4_GEOMETRY,
                page_policy: PagePolicy::Open,
                max_accesses_per_row: 0,
                power: DDR4_POWER,
                timing: TimingPicos {
                    tck: 833,
                    t_burst: 3332,
                    t_ccd_l: 5000,
                    t_rcd: 14_160,
                    t_rcd_wr: 14_160,
                    t_cl: 14_160,
                    t_cwl: 14_160,
                    t_rp: 14_160,
                    t_ras: 32_000,
                    t_rrd: 3332,
                    t_rrd_l: 4900,
                    t_xaw: 21_000,
                    activation_limit: 4,
                    t_rfc: 350_000,
                    t_refi: 7_800_000,
                    t_wr: 15_000,
                    t_wtr: 5000,
                    t_wtr_l: 5000,
                    t_rtp: 7500,
                    t_rtw: 1666,
                    t_cs: 1666,
                    t_ppd: 0,
                    t_aad: 833,
                    command_window: 10_000,
                    t_xp: 6000,
                    t_xs: 340_000,
                    two_cycle_activate: false,
                },
            },
            Self::DDR5_4400_4x8 => PresetSpec {
                geometry: DDR5_GEOMETRY,
                page_policy: PagePolicy::CloseAdaptive,
                max_accesses_per_row: 16,
                power: DDR5_POWER,
                timing: TimingPicos {
                    tck: 454,
                    t_burst: 3632,
                    t_ccd_l: 5000,
                    t_rcd: 14_545,
                    t_rcd_wr: 14_545,
                    t_cl: 14_545,
                    t_cwl: 13_637,
                    t_rp: 14_545,
                    t_ras: 32_000,
                    t_rrd: 3632,
                    t_rrd_l: 5000,
                    t_xaw: 14_545,
                    activation_limit: 4,
                    t_rfc: 295_000,
                    t_refi: 3_900_000,
                    t_wr: 30_000,
                    t_wtr: 16_137,
                    t_wtr_l: 23_637,
                    t_rtp: 7500,
                    t_rtw: 2497,
                    t_cs: 1000,
                    t_ppd: 908,
                    t_aad: 454,
                    command_window: 10_000,
                    t_xp: 7500,
                    t_xs: 295_000,
                    two_cycle_activate: false,
                },
            },
            Self::DDR5_6400_4x8 => PresetSpec {
                geometry: DDR5_GEOMETRY,
                page_policy: PagePolicy::CloseAdaptive,
                max_accesses_per_row: 16,
                power: DDR5_POWER,
                timing: TimingPicos {
                    tck: 312,
                    t_burst: 2496,
                    t_ccd_l: 5000,
                    t_rcd: 14_375,
                    t_rcd_wr: 14_375,
                    t_cl: 14_375,
                    t_cwl: 13_751,
                    t_rp: 14_375,
                    t_ras: 32_000,
                    t_rrd: 2496,
                    t_rrd_l: 5000,
                    t_xaw: 10_000,
                    activation_limit: 4,
                    t_rfc: 295_000,
                    t_refi: 3_900_000,
                    t_wr: 30_000,
                    t_wtr: 16_251,
                    t_wtr_l: 23_751,
                    t_rtp: 7500,
                    t_rtw: 1716,
                    t_cs: 1000,
                    t_ppd: 908,
                    t_aad: 312,
                    command_window: 10_000,
                    t_xp: 7500,
                    t_xs: 295_000,
                    two_cycle_activate: false,
                },
            },
            Self::DDR5_8400_4x8 => PresetSpec {
                geometry: DDR5_GEOMETRY,
                page_policy: PagePolicy::CloseAdaptive,
                max_accesses_per_row: 16,
                power: DDR5_POWER,
                timing: TimingPicos {
                    tck: 238,
                    t_burst: 1904,
                    t_ccd_l: 5000,
                    t_rcd: 14_285,
                    t_rcd_wr: 14_285,
                    t_cl: 14_285,
                    t_cwl: 13_809,
                    t_rp: 14_285,
                    t_ras: 32_000,
                    t_rrd: 1904,
                    t_rrd_l: 5000,
                    t_xaw: 10_000,
                    activation_limit: 4,
                    t_rfc: 295_000,
                    t_refi: 3_900_000,
                    t_wr: 30_000,
                    t_wtr: 16_309,
                    t_wtr_l: 23_809,
                    t_rtp: 7500,
                    t_rtw: 1309,
                    t_cs: 1000,
                    t_ppd: 908,
                    t_aad: 238,
                    command_window: 10_000,
                    t_xp: 7500,
                    t_xs: 295_000,
                    two_cycle_activate: false,
                },
            },
            Self::HBM_1000_4H_1x128 => PresetSpec {
                geometry: HBM_1000_4H_1X128_GEOMETRY,
                page_policy: PagePolicy::OpenAdaptive,
                max_accesses_per_row: 16,
                power: HBM_POWER,
                timing: TimingPicos {
                    tck: 2000,
                    t_burst: 4000,
                    t_ccd_l: 0,
                    t_rcd: 15_000,
                    t_rcd_wr: 15_000,
                    t_cl: 15_000,
                    t_cwl: 15_000,
                    t_rp: 15_000,
                    t_ras: 33_000,
                    t_rrd: 4000,
                    t_rrd_l: 0,
                    t_xaw: 30_000,
                    activation_limit: 4,
                    t_rfc: 160_000,
                    t_refi: 3_900_000,
                    t_wr: 18_000,
                    t_wtr: 10_000,
                    t_wtr_l: 10_000,
                    t_rtp: 7500,
                    t_rtw: 4000,
                    t_cs: 0,
                    t_ppd: 0,
                    t_aad: 2000,
                    command_window: 10_000,
                    t_xp: 8000,
                    t_xs: 168_000,
                    two_cycle_activate: false,
                },
            },
            Self::HBM_1000_4H_1x64 => PresetSpec {
                geometry: HBM_1000_4H_1X64_GEOMETRY,
                page_policy: PagePolicy::OpenAdaptive,
                max_accesses_per_row: 16,
                power: HBM_POWER,
                timing: TimingPicos {
                    tck: 2000,
                    t_burst: 4000,
                    t_ccd_l: 0,
                    t_rcd: 15_000,
                    t_rcd_wr: 15_000,
                    t_cl: 15_000,
                    t_cwl: 15_000,
                    t_rp: 15_000,
                    t_ras: 33_000,
                    t_rrd: 4000,
                    t_rrd_l: 0,
                    t_xaw: 30_000,
                    activation_limit: 4,
                    t_rfc: 260_000,
                    t_refi: 3_900_000,
                    t_wr: 18_000,
                    t_wtr: 10_000,
                    t_wtr_l: 10_000,
                    t_rtp: 7500,
                    t_rtw: 4000,
                    t_cs: 2000,
                    t_ppd: 0,
                    t_aad: 2000,
                    command_window: 10_000,
                    t_xp: 10_000,
                    t_xs: 65_000,
                    two_cycle_activate: false,
                },
            },
            Self::HBM_2000_4H_1x64 => PresetSpec {
                geometry: HBM_2000_4H_1X64_GEOMETRY,
                page_policy: PagePolicy::CloseAdaptive,
                max_accesses_per_row: 16,
                power: HBM_POWER,
                timing: TimingPicos {
                    tck: 1000,
                    t_burst: 2000,
                    t_ccd_l: 3000,
                    t_rcd: 12_000,
                    t_rcd_wr: 6000,
                    t_cl: 18_000,
                    t_cwl: 7000,
                    t_rp: 14_000,
                    t_ras: 28_000,
                    t_rrd: 4000,
                    t_rrd_l: 6000,
                    t_xaw: 16_000,
                    activation_limit: 4,
                    t_rfc: 220_000,
                    t_refi: 3_900_000,
                    t_wr: 14_000,
                    t_wtr: 4000,
                    t_wtr_l: 9000,
                    t_rtp: 5000,
                    t_rtw: 18_000,
                    t_cs: 0,
                    t_ppd: 0,
                    t_aad: 1000,
                    command_window: 10_000,
                    t_xp: 8000,
                    t_xs: 216_000,
                    two_cycle_activate: true,
                },
            },
            Self::HBM_6400_8H_1x64 => PresetSpec {
                geometry: HBM_8H_1X64_GEOMETRY,
                page_policy: PagePolicy::CloseAdaptive,
                max_accesses_per_row: 16,
                power: HBM_POWER,
                timing: TimingPicos {
                    tck: 625,
                    t_burst: 2500,
                    t_ccd_l: 2500,
                    t_rcd: 14_000,
                    t_rcd_wr: 8000,
                    t_cl: 18_000,
                    t_cwl: 8000,
                    t_rp: 14_000,
                    t_ras: 29_000,
                    t_rrd: 3000,
                    t_rrd_l: 4000,
                    t_xaw: 12_000,
                    activation_limit: 4,
                    t_rfc: 350_000,
                    t_refi: 3_900_000,
                    t_wr: 14_000,
                    t_wtr: 4000,
                    t_wtr_l: 9000,
                    t_rtp: 7500,
                    t_rtw: 18_000,
                    t_cs: 0,
                    t_ppd: 0,
                    t_aad: 1000,
                    command_window: 10_000,
                    t_xp: 4000,
                    t_xs: 360_000,
                    two_cycle_activate: true,
                },
            },
            Self::HBM_9600_8H_1x64 => PresetSpec {
                geometry: HBM_8H_1X64_GEOMETRY,
                page_policy: PagePolicy::CloseAdaptive,
                max_accesses_per_row: 16,
                power: HBM_POWER,
                timing: TimingPicos {
                    tck: 417,
                    t_burst: 1670,
                    t_ccd_l: 2500,
                    t_rcd: 14_000,
                    t_rcd_wr: 8000,
                    t_cl: 18_000,
                    t_cwl: 8000,
                    t_rp: 14_000,
                    t_ras: 29_000,
                    t_rrd: 3000,
                    t_rrd_l: 4000,
                    t_xaw: 12_000,
                    activation_limit: 4,
                    t_rfc: 350_000,
                    t_refi: 3_900_000,
                    t_wr: 14_000,
                    t_wtr: 4000,
                    t_wtr_l: 9000,
                    t_rtp: 7500,
                    t_rtw: 18_000,
                    t_cs: 0,
                    t_ppd: 0,
                    t_aad: 1000,
                    command_window: 10_000,
                    t_xp: 3000,
                    t_xs: 360_000,
                    two_cycle_activate: true,
                },
            },
        }
    }
}

impl PresetSpec {
    fn geometry(&self, ranks_per_channel: u32, channels: u32) -> Geometry {
        geometry(self.geometry, ranks_per_channel, channels)
    }

    fn timing(self, ticks_per_second: u64) -> Result<Timing, ConfigError> {
        let picos = self.timing;
        let convert = |name: &'static str, picoseconds: u64| {
            ticks_from_picoseconds(picoseconds, ticks_per_second).map_err(|error| match error {
                PicosecondTickError::ZeroTicksPerSecond => ConfigError::ZeroTicksPerSecond,
                PicosecondTickError::Inexact { .. } | PicosecondTickError::Overflow => {
                    ConfigError::UnrepresentableTiming {
                        name,
                        picoseconds,
                        ticks_per_second,
                    }
                }
            })
        };
        let timing = Timing {
            tck: convert("tCK", picos.tck)?,
            t_burst: convert("tBURST", picos.t_burst)?,
            t_burst_min: convert("tBURST_MIN", picos.t_burst)?,
            t_burst_max: convert("tBURST_MAX", picos.t_burst)?,
            t_ccd_l: convert("tCCD_L", picos.t_ccd_l)?,
            t_ccd_l_wr: convert("tCCD_L_WR", picos.t_ccd_l)?,
            t_rcd: convert("tRCD", picos.t_rcd)?,
            t_rcd_wr: convert("tRCD_WR", picos.t_rcd_wr)?,
            t_cl: convert("tCL", picos.t_cl)?,
            t_cwl: convert("tCWL", picos.t_cwl)?,
            t_rp: convert("tRP", picos.t_rp)?,
            t_ras: convert("tRAS", picos.t_ras)?,
            t_rrd: convert("tRRD", picos.t_rrd)?,
            t_rrd_l: convert("tRRD_L", picos.t_rrd_l)?,
            t_xaw: convert("tXAW", picos.t_xaw)?,
            activation_limit: picos.activation_limit,
            t_rfc: convert("tRFC", picos.t_rfc)?,
            t_refi: convert("tREFI", picos.t_refi)?,
            t_wr: convert("tWR", picos.t_wr)?,
            t_wtr: convert("tWTR", picos.t_wtr)?,
            t_wtr_l: convert("tWTR_L", picos.t_wtr_l)?,
            t_rtp: convert("tRTP", picos.t_rtp)?,
            t_rtw: convert("tRTW", picos.t_rtw)?,
            t_cs: convert("tCS", picos.t_cs)?,
            t_ppd: convert("tPPD", picos.t_ppd)?,
            t_aad: convert("tAAD", picos.t_aad)?,
            command_window: convert("commandWindow", picos.command_window)?,
            t_xp: convert("tXP", picos.t_xp)?,
            t_xs: convert("tXS", picos.t_xs)?,
            two_cycle_activate: picos.two_cycle_activate,
        };
        if timing.commands_per_window() == 0 {
            return Err(ConfigError::CommandWindowHasNoSlots {
                command_window: timing.command_window,
                tck: timing.tck,
            });
        }
        Ok(timing)
    }
}
impl Timing {
    pub(crate) fn commands_per_window(&self) -> u64 {
        self.command_window.0 / self.tck.0
    }
}
