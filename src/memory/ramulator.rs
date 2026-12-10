mod target;
pub(super) use target::RamulatorTarget;

use crate::address::PhysicalAddress;
use crate::clock::{PicosecondTickError, Tick, ticks_from_picoseconds};
use foldhash::HashMap;
use snafu::Snafu;
use std::ffi::{CStr, c_char};
use std::num::{NonZeroU32, NonZeroU64};
use std::ptr::NonNull;

pub const RAMULATOR_SOURCE_COMMIT: &str = env!("RAMULATOR_SOURCE_COMMIT");

const ERROR_BUFFER_BYTES: usize = 512;
const MINIMAL_DDR4_CONFIG_JSON: &str = include_str!("../../configs/ramulator/ddr4_2400r_1ch.json");

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub enum RamulatorPreset {
    #[serde(rename = "ddr4_2400r_1ch")]
    Ddr4_2400r1ch,
}

impl RamulatorPreset {
    pub const fn config_json(self) -> &'static str {
        match self {
            Self::Ddr4_2400r1ch => MINIMAL_DDR4_CONFIG_JSON,
        }
    }

    pub(crate) fn instantiate(
        self,
        ticks_per_second: u64,
        size_bytes: usize,
    ) -> Result<RamulatorBackend, String> {
        let backend = RamulatorBackend::from_json(self.config_json(), ticks_per_second)
            .map_err(|err| err.to_string())?;
        let capacity = backend.capacity_bytes();
        if size_bytes as u64 > capacity {
            return Err(format!(
                "RAM size {size_bytes} exceeds Ramulator capacity {capacity}"
            ));
        }
        Ok(backend)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RamulatorToken(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RamulatorAccessKind {
    Read,
    Write,
}

impl RamulatorAccessKind {
    const fn to_ffi(self) -> u8 {
        match self {
            Self::Read => 0,
            Self::Write => 1,
        }
    }

    const fn from_ffi(raw: u8) -> Option<Self> {
        match raw {
            0 => Some(Self::Read),
            1 => Some(Self::Write),
            _ => None,
        }
    }
}

#[derive(Debug, Snafu, PartialEq, Eq)]
pub enum RamulatorError {
    #[snafu(display(
        "invalid DRAM clock parameters: tCK_ps={tck_ps}, ticks_per_second={ticks_per_second}"
    ))]
    InvalidClock { tck_ps: u64, ticks_per_second: u64 },
    #[snafu(display(
        "inexact DRAM clock conversion: tCK_ps={tck_ps} cannot be represented exactly at {ticks_per_second} ticks/s"
    ))]
    InexactClockPeriod { tck_ps: u64, ticks_per_second: u64 },
    #[snafu(display("DRAM simulation tick overflow"))]
    TickOverflow,
    #[snafu(display("invalid DRAM access size {size_bytes}; must be within 1..={tx_bytes}"))]
    InvalidAccessSize { size_bytes: usize, tx_bytes: u32 },
    #[snafu(display("DRAM access address overflow"))]
    AddressOverflow,
    #[snafu(display(
        "DRAM access at {address:#x} ({size_bytes} B) crosses {tx_bytes}-byte transaction boundary"
    ))]
    CrossesTransactionBoundary {
        address: u64,
        size_bytes: usize,
        tx_bytes: u32,
    },
    #[snafu(display("duplicate in-flight Ramulator token {}", token.0))]
    DuplicateToken { token: RamulatorToken },
    #[snafu(display("unexpected Ramulator completion for unknown token {}", token.0))]
    UnknownCompletionToken { token: RamulatorToken },
    #[snafu(display("Ramulator completion metadata mismatch for token {}", token.0))]
    CompletionMismatch { token: RamulatorToken },
    #[snafu(display("Ramulator backend error: {message}"))]
    Backend { message: String },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DramClock {
    tck_ps: NonZeroU64,
    ticks_per_second: NonZeroU64,
    cycle_ticks: NonZeroU64,
}

impl DramClock {
    pub fn exact(tck_ps: u64, ticks_per_second: u64) -> Result<Self, RamulatorError> {
        let Some(tck_ps_nz) = NonZeroU64::new(tck_ps) else {
            return Err(RamulatorError::InvalidClock {
                tck_ps,
                ticks_per_second,
            });
        };
        let Some(tps_nz) = NonZeroU64::new(ticks_per_second) else {
            return Err(RamulatorError::InvalidClock {
                tck_ps,
                ticks_per_second,
            });
        };
        let ticks =
            ticks_from_picoseconds(tck_ps, ticks_per_second).map_err(|error| match error {
                PicosecondTickError::ZeroTicksPerSecond => RamulatorError::InvalidClock {
                    tck_ps,
                    ticks_per_second,
                },
                PicosecondTickError::Inexact { .. } => RamulatorError::InexactClockPeriod {
                    tck_ps,
                    ticks_per_second,
                },
                PicosecondTickError::Overflow => RamulatorError::TickOverflow,
            })?;
        let cycle_ticks = NonZeroU64::new(ticks.0).ok_or(RamulatorError::InexactClockPeriod {
            tck_ps,
            ticks_per_second,
        })?;
        Ok(Self {
            tck_ps: tck_ps_nz,
            ticks_per_second: tps_nz,
            cycle_ticks,
        })
    }

    pub const fn tck_ps(self) -> u64 {
        self.tck_ps.get()
    }

    pub const fn ticks_per_second(self) -> u64 {
        self.ticks_per_second.get()
    }

    pub const fn cycle_ticks(self) -> Tick {
        Tick(self.cycle_ticks.get())
    }

    pub fn tick_for_cycle(self, cycle: u64) -> Result<Tick, RamulatorError> {
        cycle
            .checked_mul(self.cycle_ticks.get())
            .map(Tick)
            .ok_or(RamulatorError::TickOverflow)
    }

    pub fn next_tick(self, current: Tick) -> Result<Tick, RamulatorError> {
        current
            .0
            .checked_add(self.cycle_ticks.get())
            .map(Tick)
            .ok_or(RamulatorError::TickOverflow)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RamulatorGranularity {
    tx_bytes: NonZeroU32,
}

impl RamulatorGranularity {
    pub const fn new(tx_bytes: NonZeroU32) -> Self {
        Self { tx_bytes }
    }

    pub const fn tx_bytes(self) -> u32 {
        self.tx_bytes.get()
    }

    pub fn validate_access(
        self,
        address: PhysicalAddress,
        size_bytes: usize,
    ) -> Result<u32, RamulatorError> {
        let tx = self.tx_bytes.get();
        if size_bytes == 0 || size_bytes > tx as usize {
            return Err(RamulatorError::InvalidAccessSize {
                size_bytes,
                tx_bytes: tx,
            });
        }
        let span = u64::try_from(size_bytes - 1).map_err(|_| RamulatorError::AddressOverflow)?;
        let last = address
            .0
            .checked_add(span)
            .ok_or(RamulatorError::AddressOverflow)?;
        let tx_u64 = u64::from(tx);
        if address.0 / tx_u64 != last / tx_u64 {
            return Err(RamulatorError::CrossesTransactionBoundary {
                address: address.0,
                size_bytes,
                tx_bytes: tx,
            });
        }
        Ok(size_bytes as u32)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SendOutcome {
    Accepted { synchronous_completions: usize },
    Rejected,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RamulatorCompletion {
    pub token: RamulatorToken,
    pub address: PhysicalAddress,
    pub kind: RamulatorAccessKind,
    pub arrive_cycle: i64,
    pub depart_cycle: i64,
    pub synchronous: bool,
}

#[derive(Clone, Copy, Debug)]
struct InFlightRequest {
    address: PhysicalAddress,
    kind: RamulatorAccessKind,
}

#[repr(C)]
struct RawHandle {
    _private: [u8; 0],
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct RawCompletion {
    token: u64,
    address: u64,
    arrive_cycle: i64,
    depart_cycle: i64,
    kind: u8,
    synchronous: u8,
}

unsafe extern "C" {
    fn gem5rs_ramulator_create(
        config_json: *const c_char,
        config_len: usize,
        out_handle: *mut *mut RawHandle,
        err_buf: *mut c_char,
        err_cap: usize,
    ) -> i32;
    fn gem5rs_ramulator_destroy(handle: *mut RawHandle);
    fn gem5rs_ramulator_tx_bytes(handle: *const RawHandle) -> u32;
    fn gem5rs_ramulator_tck_ps(handle: *const RawHandle) -> u64;
    fn gem5rs_ramulator_capacity_bytes(handle: *const RawHandle) -> u64;
    fn gem5rs_ramulator_write_bus_cycles(handle: *const RawHandle) -> u64;
    fn gem5rs_ramulator_cycle(handle: *const RawHandle) -> u64;
    fn gem5rs_ramulator_pending_completions(handle: *const RawHandle) -> usize;
    fn gem5rs_ramulator_try_send(
        handle: *mut RawHandle,
        token: u64,
        kind: u8,
        address: u64,
        size_bytes: u32,
        ingress_id: i32,
        out_accepted: *mut u8,
        out_sync_completions: *mut usize,
        err_buf: *mut c_char,
        err_cap: usize,
    ) -> i32;
    fn gem5rs_ramulator_tick(handle: *mut RawHandle, err_buf: *mut c_char, err_cap: usize) -> i32;
    fn gem5rs_ramulator_drain_completions(
        handle: *mut RawHandle,
        out_buf: *mut RawCompletion,
        cap: usize,
    ) -> usize;
    fn gem5rs_ramulator_finalize(
        handle: *mut RawHandle,
        err_buf: *mut c_char,
        err_cap: usize,
    ) -> i32;
}

fn decode_error(buf: &[c_char]) -> RamulatorError {
    let message = unsafe { CStr::from_ptr(buf.as_ptr()) }
        .to_string_lossy()
        .into_owned();
    RamulatorError::Backend { message }
}

pub struct RamulatorBackend {
    handle: NonNull<RawHandle>,
    clock: DramClock,
    granularity: RamulatorGranularity,
    in_flight: HashMap<u64, InFlightRequest>,
}

impl RamulatorBackend {
    pub const fn minimal_ddr4_config_json() -> &'static str {
        RamulatorPreset::Ddr4_2400r1ch.config_json()
    }

    pub fn from_json(config_json: &str, ticks_per_second: u64) -> Result<Self, RamulatorError> {
        let mut raw_handle: *mut RawHandle = std::ptr::null_mut();
        let mut err_buf = [0 as c_char; ERROR_BUFFER_BYTES];
        let status = unsafe {
            gem5rs_ramulator_create(
                config_json.as_ptr().cast(),
                config_json.len(),
                &mut raw_handle,
                err_buf.as_mut_ptr(),
                err_buf.len(),
            )
        };
        if status != 0 {
            return Err(decode_error(&err_buf));
        }
        let handle = NonNull::new(raw_handle).ok_or_else(|| RamulatorError::Backend {
            message: "Ramulator bridge returned null handle".into(),
        })?;
        let tx_raw = unsafe { gem5rs_ramulator_tx_bytes(handle.as_ptr()) };
        let tck_ps = unsafe { gem5rs_ramulator_tck_ps(handle.as_ptr()) };
        let tx_bytes = match NonZeroU32::new(tx_raw) {
            Some(tx) => tx,
            None => {
                unsafe { gem5rs_ramulator_destroy(handle.as_ptr()) };
                return Err(RamulatorError::Backend {
                    message: "Ramulator reported zero tx_bytes".into(),
                });
            }
        };
        let clock = match DramClock::exact(tck_ps, ticks_per_second) {
            Ok(clock) => clock,
            Err(err) => {
                unsafe { gem5rs_ramulator_destroy(handle.as_ptr()) };
                return Err(err);
            }
        };
        Ok(Self {
            handle,
            clock,
            granularity: RamulatorGranularity::new(tx_bytes),
            in_flight: HashMap::default(),
        })
    }

    pub const fn tx_bytes(&self) -> u32 {
        self.granularity.tx_bytes()
    }

    pub const fn granularity(&self) -> RamulatorGranularity {
        self.granularity
    }

    pub const fn tck_ps(&self) -> u64 {
        self.clock.tck_ps()
    }

    pub const fn clock(&self) -> DramClock {
        self.clock
    }

    fn capacity_bytes(&self) -> u64 {
        unsafe { gem5rs_ramulator_capacity_bytes(self.handle.as_ptr()) }
    }

    fn write_bus_cycles(&self) -> u64 {
        unsafe { gem5rs_ramulator_write_bus_cycles(self.handle.as_ptr()) }
    }

    pub fn cycle(&self) -> u64 {
        unsafe { gem5rs_ramulator_cycle(self.handle.as_ptr()) }
    }

    pub fn in_flight_count(&self) -> usize {
        self.in_flight.len()
    }

    pub fn pending_completions(&self) -> usize {
        unsafe { gem5rs_ramulator_pending_completions(self.handle.as_ptr()) }
    }

    pub fn is_drained(&self) -> bool {
        self.in_flight.is_empty() && self.pending_completions() == 0
    }

    pub fn try_send(
        &mut self,
        token: RamulatorToken,
        kind: RamulatorAccessKind,
        address: PhysicalAddress,
        size_bytes: usize,
        ingress_id: i32,
    ) -> Result<SendOutcome, RamulatorError> {
        let validated_size = self.granularity.validate_access(address, size_bytes)?;
        if self.in_flight.contains_key(&token.0) {
            return Err(RamulatorError::DuplicateToken { token });
        }
        self.in_flight
            .insert(token.0, InFlightRequest { address, kind });

        let mut accepted: u8 = 0;
        let mut sync_completions: usize = 0;
        let mut err_buf = [0 as c_char; ERROR_BUFFER_BYTES];
        let status = unsafe {
            gem5rs_ramulator_try_send(
                self.handle.as_ptr(),
                token.0,
                kind.to_ffi(),
                address.0,
                validated_size,
                ingress_id,
                &mut accepted,
                &mut sync_completions,
                err_buf.as_mut_ptr(),
                err_buf.len(),
            )
        };
        if status != 0 {
            self.in_flight.remove(&token.0);
            return Err(decode_error(&err_buf));
        }
        if accepted == 0 {
            self.in_flight.remove(&token.0);
            return Ok(SendOutcome::Rejected);
        }
        Ok(SendOutcome::Accepted {
            synchronous_completions: sync_completions,
        })
    }

    pub fn tick(&mut self) -> Result<Tick, RamulatorError> {
        let next_cycle = self
            .cycle()
            .checked_add(1)
            .ok_or(RamulatorError::TickOverflow)?;
        let next_tick = self.clock.tick_for_cycle(next_cycle)?;
        let mut err_buf = [0 as c_char; ERROR_BUFFER_BYTES];
        let status = unsafe {
            gem5rs_ramulator_tick(self.handle.as_ptr(), err_buf.as_mut_ptr(), err_buf.len())
        };
        if status != 0 {
            return Err(decode_error(&err_buf));
        }
        Ok(next_tick)
    }

    pub fn drain_completions(&mut self) -> Result<Vec<RamulatorCompletion>, RamulatorError> {
        let pending = self.pending_completions();
        if pending == 0 {
            return Ok(Vec::new());
        }
        let mut raw = vec![RawCompletion::default(); pending];
        let drained = unsafe {
            gem5rs_ramulator_drain_completions(self.handle.as_ptr(), raw.as_mut_ptr(), raw.len())
        };
        let mut completions = Vec::with_capacity(drained);
        for item in &raw[..drained] {
            let token = RamulatorToken(item.token);
            let kind = RamulatorAccessKind::from_ffi(item.kind)
                .ok_or(RamulatorError::CompletionMismatch { token })?;
            let Some(expected) = self.in_flight.remove(&token.0) else {
                return Err(RamulatorError::UnknownCompletionToken { token });
            };
            let address = PhysicalAddress(item.address);
            if expected.address != address || expected.kind != kind {
                return Err(RamulatorError::CompletionMismatch { token });
            }
            completions.push(RamulatorCompletion {
                token,
                address,
                kind,
                arrive_cycle: item.arrive_cycle,
                depart_cycle: item.depart_cycle,
                synchronous: item.synchronous != 0,
            });
        }
        Ok(completions)
    }

    pub fn finalize(&mut self) -> Result<(), RamulatorError> {
        let mut err_buf = [0 as c_char; ERROR_BUFFER_BYTES];
        let status = unsafe {
            gem5rs_ramulator_finalize(self.handle.as_ptr(), err_buf.as_mut_ptr(), err_buf.len())
        };
        if status != 0 {
            return Err(decode_error(&err_buf));
        }
        Ok(())
    }
}

impl Drop for RamulatorBackend {
    fn drop(&mut self) {
        unsafe { gem5rs_ramulator_destroy(self.handle.as_ptr()) };
    }
}
