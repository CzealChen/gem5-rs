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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Bank(pub u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BankGroup(pub u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Row(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BurstColumn(pub u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DecodedAddress {
    pub bank: Bank,
    pub bank_group: BankGroup,
    pub row: Row,
    pub column: BurstColumn,
    pub burst: PhysicalAddress,
    pub byte_in_burst: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct Snapshot {
    pub aperture_start: PhysicalAddress,
    pub aperture_end: PhysicalAddress,
    pub ticks_per_second: u64,
    pub timing: Timing,
    pub geometry: Geometry,
    pub page_policy: PagePolicy,
    pub max_accesses_per_row: u32,
    pub address_mapping: AddressMapping,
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
        }
    }
}

impl std::error::Error for ConfigError {}

#[derive(Clone, Debug)]
pub struct Config(Box<Snapshot>);

pub(super) const BANKS_PER_RANK: u32 = 16;

impl Config {
    pub fn ddr4_2400_8x8(
        aperture: Range<PhysicalAddress>,
        ticks_per_second: u64,
    ) -> Result<Self, ConfigError> {
        const CHANNELS: u32 = 1;
        const RANKS_PER_CHANNEL: u32 = 1;
        const BANK_GROUPS_PER_RANK: u32 = 4;
        const DEVICES_PER_RANK: u64 = 8;
        const DEVICE_BUS_WIDTH_BITS: u64 = 8;
        const BURST_LENGTH: u64 = 8;
        const DEVICE_ROW_BUFFER_BYTES: u64 = 1 << 10;
        const DEVICE_SIZE_BYTES: u64 = 1 << 30;

        let burst_bytes = DEVICES_PER_RANK * BURST_LENGTH * DEVICE_BUS_WIDTH_BITS / 8;
        let row_buffer_bytes = DEVICES_PER_RANK * DEVICE_ROW_BUFFER_BYTES;
        let capacity_bytes = DEVICE_SIZE_BYTES * DEVICES_PER_RANK * u64::from(RANKS_PER_CHANNEL);
        let rows_per_bank = capacity_bytes
            / (row_buffer_bytes * u64::from(BANKS_PER_RANK) * u64::from(RANKS_PER_CHANNEL));
        let geometry = Geometry {
            channels: CHANNELS,
            ranks_per_channel: RANKS_PER_CHANNEL,
            bank_groups_per_rank: BANK_GROUPS_PER_RANK,
            banks_per_rank: BANKS_PER_RANK,
            rows_per_bank,
            burst_bytes,
            row_buffer_bytes,
            capacity_bytes,
        };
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
        let timing = Timing::ddr4_2400_8x8(ticks_per_second)?;
        Ok(Self(Box::new(Snapshot {
            aperture_start: aperture.start,
            aperture_end: aperture.end,
            ticks_per_second,
            timing,
            geometry,
            page_policy: PagePolicy::Open,
            max_accesses_per_row: 0,
            address_mapping: AddressMapping::RoRaBaCoCh,
        })))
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
        let (column, bank, row) = match config.address_mapping {
            AddressMapping::RoRaBaCoCh | AddressMapping::RoRaBaChCo => {
                let bank_index = burst_index / columns_per_row;
                (
                    burst_index % columns_per_row,
                    bank_index % banks,
                    bank_index / banks,
                )
            }
            AddressMapping::RoCoRaBaCh => {
                let after_bank = burst_index / banks;
                (
                    after_bank % columns_per_row,
                    burst_index % banks,
                    after_bank / columns_per_row,
                )
            }
        };
        let bank_group = bank % u64::from(config.geometry.bank_groups_per_rank);
        let to_u32 = |value: u64| u32::try_from(value).map_err(|_| Fault::AddressOverflow);
        Ok(DecodedAddress {
            bank: Bank(to_u32(bank)?),
            bank_group: BankGroup(to_u32(bank_group)?),
            row: Row(row),
            column: BurstColumn(to_u32(column)?),
            burst: PhysicalAddress(address.0 - byte_in_burst),
            byte_in_burst: to_u32(byte_in_burst)?,
        })
    }
}

impl Timing {
    fn ddr4_2400_8x8(ticks_per_second: u64) -> Result<Self, ConfigError> {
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
        let tck = convert("tCK", 833)?;
        let command_window = convert("commandWindow", 10_000)?;
        let t_burst = convert("tBURST", 3332)?;
        let t_ccd_l = convert("tCCD_L", 5000)?;
        let t_rcd = convert("tRCD", 14_160)?;
        let t_cl = convert("tCL", 14_160)?;
        let t_wtr = convert("tWTR", 5000)?;
        let timing = Self {
            tck,
            t_burst,
            t_burst_min: t_burst,
            t_burst_max: t_burst,
            t_ccd_l,
            t_ccd_l_wr: t_ccd_l,
            t_rcd,
            t_rcd_wr: t_rcd,
            t_cl,
            t_cwl: t_cl,
            t_rp: convert("tRP", 14_160)?,
            t_ras: convert("tRAS", 32_000)?,
            t_rrd: convert("tRRD", 3332)?,
            t_rrd_l: convert("tRRD_L", 4900)?,
            t_xaw: convert("tXAW", 21_000)?,
            activation_limit: 4,
            t_rfc: convert("tRFC", 350_000)?,
            t_refi: convert("tREFI", 7_800_000)?,
            t_wr: convert("tWR", 15_000)?,
            t_wtr,
            t_wtr_l: t_wtr,
            t_rtp: convert("tRTP", 7500)?,
            t_rtw: convert("tRTW", 1666)?,
            t_cs: convert("tCS", 1666)?,
            t_ppd: convert("tPPD", 0)?,
            t_aad: tck,
            command_window,
        };
        if timing.commands_per_window() == 0 {
            return Err(ConfigError::CommandWindowHasNoSlots {
                command_window: timing.command_window,
                tck: timing.tck,
            });
        }
        Ok(timing)
    }

    pub(crate) fn commands_per_window(&self) -> u64 {
        self.command_window.0 / self.tck.0
    }
}
