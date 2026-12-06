//! Event-driven transactions shared by request sources and memory targets.

pub(crate) mod access;
mod atomic;
mod data;
use atomic::StorageDomain;
pub use atomic::{AtomicKind, AtomicWidth};
pub use data::ReadData;
pub mod bandwidth;
pub mod cache;
pub(crate) mod fabric;
pub mod ramulator;
use crate::address::PhysicalAddress;
pub use fabric::InterconnectStats;
use std::num::NonZeroU64;

pub type SourceId = usize;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Operation {
    PageTableRead,
    Fetch {
        size: usize,
    },
    Read {
        size: usize,
    },
    Write {
        data: Vec<u8>,
    },
    Atomic {
        kind: AtomicKind,
        width: AtomicWidth,
        operand: u64,
    },
    CompareExchange {
        expected: u64,
        replacement: u64,
    },
}

impl Operation {
    fn size(&self) -> usize {
        match self {
            Self::Fetch { size } | Self::Read { size } => *size,
            Self::Write { data } => data.len(),
            Self::Atomic { width, .. } => width.bytes(),
            Self::PageTableRead | Self::CompareExchange { .. } => 8,
        }
    }

    fn carries_write_data(&self) -> bool {
        match self {
            Self::Write { .. } | Self::CompareExchange { .. } => true,
            Self::Atomic { kind, .. } => *kind != AtomicKind::LoadReserved,
            Self::Fetch { .. } | Self::Read { .. } | Self::PageTableRead => false,
        }
    }

    fn payload_bytes(&self) -> u64 {
        match self {
            Self::CompareExchange { .. } => 16,
            _ if self.carries_write_data() => self.size() as u64,
            _ => 0,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    pub source: SourceId,
    pub initiator: Option<SourceId>,
    pub id: u64,
    pub address: PhysicalAddress,
    pub operation: Operation,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
pub enum Fault {
    ZeroSize,
    AddressOverflow,
    Unmapped,
    CrossesRoute,
    Misaligned,
    InvalidMmioAccess,
    ExitAlreadyRequested,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResponseResult {
    ReadData(ReadData),
    WriteAck,
    Fault(Fault),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Response {
    pub source: SourceId,
    pub id: u64,
    pub result: ResponseResult,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SourceEvent {
    Wake,
    Response(Response),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SourceAction {
    SynchronizeInstructions {
        id: u64,
    },
    WriteFailure {
        id: u64,
        address: u64,
        reason: String,
    },
    Send {
        at: u64,
        id: u64,
        address: PhysicalAddress,
        operation: Operation,
    },
    WakeAt(u64),
    WaitForInterrupt,
    Withdraw {
        id: u64,
        output: usize,
    },
    Stop(String),
    Exit(u64),
}

/// A request producer driven by its timers and transaction responses.
pub trait Source {
    fn next_interrupt_wake(&self, _at: u64) -> Option<u64> {
        None
    }
    fn buffered_byte(&self, _address: u64) -> Option<u8> {
        None
    }
    fn buffered_writes(&self) -> (usize, Option<u64>) {
        (0, None)
    }
    fn drain_store(&mut self, _at: u64) -> Option<SourceAction> {
        None
    }
    fn request_window(&self) -> std::num::NonZeroUsize {
        std::num::NonZeroUsize::MIN
    }

    fn take_roi_boundary(&mut self) -> Option<(bool, crate::memory::Counters)> {
        None
    }
    fn cpu_counters(&self, _at: u64) -> Counters {
        Counters::new()
    }

    /// A pipelined source can defer an acknowledged exit until writeback.
    fn defer_exit(&mut self, _code: u64) -> bool {
        false
    }

    /// Local output number used for this request.
    fn output(&self, _operation: &Operation) -> usize {
        0
    }

    fn on_event(&mut self, at: u64, event: SourceEvent) -> Vec<SourceAction>;
}

impl<S: Source + ?Sized> Source for &mut S {
    fn next_interrupt_wake(&self, at: u64) -> Option<u64> {
        (**self).next_interrupt_wake(at)
    }
    fn buffered_byte(&self, address: u64) -> Option<u8> {
        (**self).buffered_byte(address)
    }
    fn buffered_writes(&self) -> (usize, Option<u64>) {
        (**self).buffered_writes()
    }
    fn drain_store(&mut self, at: u64) -> Option<SourceAction> {
        (**self).drain_store(at)
    }
    fn request_window(&self) -> std::num::NonZeroUsize {
        (**self).request_window()
    }

    fn take_roi_boundary(&mut self) -> Option<(bool, crate::memory::Counters)> {
        (**self).take_roi_boundary()
    }
    fn cpu_counters(&self, at: u64) -> Counters {
        (**self).cpu_counters(at)
    }

    fn defer_exit(&mut self, code: u64) -> bool {
        (**self).defer_exit(code)
    }

    fn output(&self, operation: &Operation) -> usize {
        (**self).output(operation)
    }

    fn on_event(&mut self, at: u64, event: SourceEvent) -> Vec<SourceAction> {
        (**self).on_event(at, event)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    FixedRam {
        bandwidth: Option<bandwidth::Bandwidth>,
        issue_interval: crate::clock::Tick,
        size_bytes: usize,
        latency: u64,
        capacity: usize,
    },
    BankedRam {
        size_bytes: usize,
        latency: u64,
        bank_bytes: usize,
    },
    ExitMmio {
        width: usize,
        latency: u64,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Route {
    pub base: u64,
    pub target: Target,
}

/// Offsets are relative to the route's base. The machine checks that the complete
/// access fits inside the route before calling the target.
pub trait MemoryTarget {
    fn observe(&self, _offset: usize) -> Option<u8> {
        None
    }
    /// Exactly-once notification after acceptance and response scheduling.
    /// Rejected requests never reach this method.
    fn accepted(&mut self, _at: u64, _offset: usize, _request: &Request) {}
    /// Validate the request and choose a lane from the registered capacities at arrival.
    /// Retries use the same lane and preserve the original request.
    fn select_lane(&self, offset: usize, request: &Request) -> Result<usize, Fault>;

    /// Service time measured from the grant at `at`.
    fn service_latency(&self, at: u64, offset: usize, request: &Request) -> NonZeroU64;

    /// Apply the access at its completion tick and produce its terminal result.
    fn complete(&mut self, at: u64, offset: usize, request: &Request) -> TargetCompletion;

    /// Initialize a routed byte span during assembly.
    fn initialize(&mut self, _offset: usize, _data: &[u8]) -> Result<(), String> {
        Err("initialization requires a writable RAM target".into())
    }
}

pub enum TargetCompletion {
    Respond(ResponseResult),
    /// Acknowledge the write and request machine exit. The first exit code wins;
    /// the machine delivers all accepted responses before stopping.
    Exit(u64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RunLimits {
    pub events: u64,
    pub ticks: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StopReason {
    Idle,
    Exit(u64),
    SourceStopped { source: SourceId, reason: String },
    EventLimit,
    TickLimit,
    SimulationError,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Transaction {
    pub parent_id: Option<u64>,
    pub merged_into: Option<(SourceId, u64)>,
    pub parent_source: Option<SourceId>,
    pub request: Request,
    pub arrived_at: u64,
    /// Ticks at which this transaction competed for acceptance.
    pub attempts: Vec<u64>,
    /// Attempts following a capacity notification.
    pub retries: Vec<u64>,
    pub accepted_at: Option<u64>,
    pub completed_at: Option<u64>,
    pub withdrawn_at: Option<u64>,
    pub delivered_at: Option<u64>,
    pub delivery_order: Option<u64>,
    pub result: Option<ResponseResult>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TransactionState {
    Withdrawn,
    Waiting,
    Accepted,
    Completed,
    Delivered,
}

impl Transaction {
    pub fn state(&self) -> TransactionState {
        if self.withdrawn_at.is_some() {
            TransactionState::Withdrawn
        } else if self.delivered_at.is_some() {
            TransactionState::Delivered
        } else if self.completed_at.is_some() {
            TransactionState::Completed
        } else if self.accepted_at.is_some() {
            TransactionState::Accepted
        } else {
            TransactionState::Waiting
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize)]
pub struct TransactionStats {
    pub accepted: u64,
    pub rejected: u64,
    pub retries: u64,
    pub fetches: u64,
    pub reads: u64,
    pub writes: u64,
}

impl TransactionStats {
    fn accept(&mut self, operation: &Operation) {
        self.accepted += 1;
        match operation {
            Operation::Fetch { .. } => self.fetches += 1,
            Operation::Read { .. }
            | Operation::PageTableRead
            | Operation::Atomic {
                kind: AtomicKind::LoadReserved,
                ..
            } => self.reads += 1,
            Operation::Write { .. }
            | Operation::Atomic { .. }
            | Operation::CompareExchange { .. } => self.writes += 1,
        }
    }
}

pub type Counters = std::collections::BTreeMap<String, u64>;
pub(crate) fn counters(stats: &impl serde::Serialize) -> Counters {
    serde_json::from_value(serde_json::to_value(stats).expect("numeric counters"))
        .expect("unsigned counter fields")
}
pub type Layers = std::collections::BTreeMap<String, Counters>;

pub type Observations = std::collections::BTreeMap<String, Vec<(u64, u8, u8)>>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunResult {
    pub failure: Option<RunFailure>,
    pub layers: Layers,
    pub region_layers: Vec<Layers>,
    pub measurement_end: u64,
    pub drain_complete: bool,
    pub outstanding: usize,

    pub caches: std::collections::BTreeMap<String, cache::CacheStats>,
    pub observations: Observations,
    pub stats: TransactionStats,
    pub interconnects: std::collections::BTreeMap<String, InterconnectStats>,
    pub stop: StopReason,
    pub tick: u64,
    pub events: u64,
    pub transactions: Vec<Transaction>,
    pub cache_transfers: Vec<Transaction>,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct RunFailure {
    pub component: String,
    pub source: SourceId,
    pub id: u64,
    pub address: u64,
    pub writeback_address: Option<u64>,
    pub message: String,
}

struct Ram {
    domain: StorageDomain,
    bytes: Vec<u8>,
    bank_bytes: Option<usize>,
    latency: NonZeroU64,
}

impl MemoryTarget for Ram {
    fn observe(&self, offset: usize) -> Option<u8> {
        self.bytes.get(offset).copied()
    }
    fn select_lane(&self, offset: usize, request: &Request) -> Result<usize, Fault> {
        if !request
            .address
            .0
            .is_multiple_of(request.operation.size() as u64)
        {
            return Err(Fault::Misaligned);
        }
        Ok(self.bank_bytes.map_or(0, |stripe| offset / stripe % 2))
    }

    fn service_latency(&self, _at: u64, _offset: usize, _request: &Request) -> NonZeroU64 {
        self.latency
    }

    fn complete(&mut self, _at: u64, offset: usize, request: &Request) -> TargetCompletion {
        let area = &mut self.bytes[offset..offset + request.operation.size()];
        TargetCompletion::Respond(
            self.domain
                .access(
                    request.initiator,
                    request.address.0,
                    &request.operation,
                    area,
                )
                .0,
        )
    }

    fn initialize(&mut self, offset: usize, data: &[u8]) -> Result<(), String> {
        self.bytes[offset..offset + data.len()].copy_from_slice(data);
        Ok(())
    }
}

struct ExitRegister {
    width: usize,
    latency: NonZeroU64,
}

impl MemoryTarget for ExitRegister {
    fn select_lane(&self, offset: usize, request: &Request) -> Result<usize, Fault> {
        match &request.operation {
            Operation::Write { data } if offset == 0 && data.len() == self.width => Ok(0),
            _ => Err(Fault::InvalidMmioAccess),
        }
    }

    fn service_latency(&self, _at: u64, _offset: usize, _request: &Request) -> NonZeroU64 {
        self.latency
    }

    fn complete(&mut self, _at: u64, _offset: usize, request: &Request) -> TargetCompletion {
        let Operation::Write { data } = &request.operation else {
            unreachable!()
        };
        let mut code = [0; 8];
        code[..data.len()].copy_from_slice(data);
        TargetCompletion::Exit(u64::from_le_bytes(code))
    }

    fn initialize(&mut self, _offset: usize, _data: &[u8]) -> Result<(), String> {
        Err("targets MMIO".into())
    }
}

mod system;
pub use system::{PrivateComponent, System};
