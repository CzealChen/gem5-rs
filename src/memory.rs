pub(crate) mod access;
mod atomic;
mod data;
mod fixed;
use atomic::StorageDomain;
pub use atomic::{AtomicKind, AtomicWidth};
pub use data::ReadData;
pub use fixed::{FixedDevice, FixedTarget};
pub mod bandwidth;
pub mod cache;
pub(crate) mod fabric;
pub mod ramulator;
use crate::address::PhysicalAddress;
use crate::clock::Tick;
pub use fabric::InterconnectStats;
use std::num::NonZeroU64;

pub type SourceId = usize;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TargetRequestId(pub u64);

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
    CancelPending,
    Stop(String),
    Exit(u64),
}

pub trait Source {
    fn request_window(&self) -> std::num::NonZeroUsize {
        std::num::NonZeroUsize::MIN
    }

    fn output(&self, _operation: &Operation) -> usize {
        0
    }

    fn has_pending_work(&self) -> bool {
        false
    }

    fn on_stop(&mut self) {}

    fn on_withdraw(&mut self, _id: u64) {}

    fn on_event(&mut self, at: u64, event: SourceEvent) -> Vec<SourceAction>;
}

pub trait CpuSource: Source {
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

    fn take_roi_boundary(&mut self) -> Option<(bool, Counters)> {
        None
    }

    fn cpu_counters(&self, _at: u64) -> Counters {
        Counters::new()
    }

    fn defer_exit(&mut self, _code: u64) -> bool {
        false
    }
}

impl<S: Source + ?Sized> Source for &mut S {
    fn request_window(&self) -> std::num::NonZeroUsize {
        (**self).request_window()
    }

    fn output(&self, operation: &Operation) -> usize {
        (**self).output(operation)
    }

    fn has_pending_work(&self) -> bool {
        (**self).has_pending_work()
    }

    fn on_stop(&mut self) {
        (**self).on_stop();
    }

    fn on_withdraw(&mut self, id: u64) {
        (**self).on_withdraw(id);
    }

    fn on_event(&mut self, at: u64, event: SourceEvent) -> Vec<SourceAction> {
        (**self).on_event(at, event)
    }
}

impl<S: CpuSource + ?Sized> CpuSource for &mut S {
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

    fn take_roi_boundary(&mut self) -> Option<(bool, Counters)> {
        (**self).take_roi_boundary()
    }

    fn cpu_counters(&self, at: u64) -> Counters {
        (**self).cpu_counters(at)
    }

    fn defer_exit(&mut self, code: u64) -> bool {
        (**self).defer_exit(code)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    FixedRam {
        bandwidth: Option<bandwidth::Bandwidth>,
        issue_interval: Tick,
        size_bytes: usize,
        latency: u64,
        capacity: usize,
    },
    BankedRam {
        size_bytes: usize,
        latency: u64,
        bank_bytes: usize,
    },
    Ramulator {
        size_bytes: usize,
        ticks_per_second: u64,
        preset: ramulator::RamulatorPreset,
    },
    ExitMmio {
        width: usize,
        latency: u64,
    },
}

impl Target {
    pub(crate) const fn ram_size(self) -> Option<usize> {
        match self {
            Self::FixedRam { size_bytes, .. }
            | Self::BankedRam { size_bytes, .. }
            | Self::Ramulator { size_bytes, .. } => Some(size_bytes),
            Self::ExitMmio { .. } => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Route {
    pub base: u64,
    pub target: Target,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TargetSend {
    Accepted,
    Rejected,
    Fault(Fault),
}

pub struct TargetCompletionEvent {
    pub id: TargetRequestId,
    pub completion: TargetCompletion,
}

pub struct TargetContext {
    now: Tick,
    completions: Vec<TargetCompletionEvent>,
    next_wake: Option<Tick>,
    retry_ready: bool,
    source_wakes: Vec<SourceId>,
}

impl TargetContext {
    pub(crate) fn new(now: Tick) -> Self {
        Self {
            now,
            completions: Vec::new(),
            next_wake: None,
            retry_ready: false,
            source_wakes: Vec::new(),
        }
    }

    pub const fn now(&self) -> Tick {
        self.now
    }

    pub fn complete(&mut self, id: TargetRequestId, completion: TargetCompletion) {
        self.completions
            .push(TargetCompletionEvent { id, completion });
    }

    pub fn wake_at(&mut self, at: Tick) {
        self.next_wake = Some(match self.next_wake {
            Some(current) => current.min(at),
            None => at,
        });
    }

    pub fn notify_retry(&mut self) {
        self.retry_ready = true;
    }
}

pub trait MemoryTarget {
    fn first_wake(&self) -> Option<Tick> {
        None
    }

    fn observe(&self, _offset: usize) -> Option<u8> {
        None
    }

    fn validate(&self, _offset: usize, _request: &Request) -> Result<(), Fault> {
        Ok(())
    }

    fn earliest_send(&self, now: Tick) -> Result<Tick, String> {
        Ok(now)
    }

    fn try_send(
        &mut self,
        id: TargetRequestId,
        offset: usize,
        request: &Request,
        ctx: &mut TargetContext,
    ) -> Result<TargetSend, String>;

    fn advance(&mut self, ctx: &mut TargetContext) -> Result<(), String>;

    fn pending_work(&self) -> usize;

    fn dram_counters(&self) -> Option<Counters> {
        None
    }

    fn initialize(&mut self, _offset: usize, _data: &[u8]) -> Result<(), String> {
        Err("initialization requires a writable RAM target".into())
    }
}

pub enum TargetCompletion {
    Respond(ResponseResult),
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
    pub attempts: Vec<u64>,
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

struct RamStorage {
    domain: StorageDomain,
    bytes: Vec<u8>,
}

impl RamStorage {
    fn new(domain: StorageDomain, size: usize) -> Result<Self, String> {
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(size)
            .map_err(|err| err.to_string())?;
        bytes.resize(size, 0);
        Ok(Self { domain, bytes })
    }

    fn observe(&self, offset: usize) -> Option<u8> {
        self.bytes.get(offset).copied()
    }

    fn validate(request: &Request) -> Result<(), Fault> {
        if !request
            .address
            .0
            .is_multiple_of(request.operation.size() as u64)
        {
            return Err(Fault::Misaligned);
        }
        Ok(())
    }

    fn access(&mut self, offset: usize, request: &Request) -> ResponseResult {
        let area = &mut self.bytes[offset..offset + request.operation.size()];
        self.domain
            .access(
                request.initiator,
                request.address.0,
                &request.operation,
                area,
            )
            .0
    }

    fn initialize(&mut self, offset: usize, data: &[u8]) {
        self.bytes[offset..offset + data.len()].copy_from_slice(data);
    }
}

struct Ram {
    storage: RamStorage,
    bank_bytes: Option<usize>,
    latency: NonZeroU64,
}

impl FixedDevice for Ram {
    fn observe(&self, offset: usize) -> Option<u8> {
        self.storage.observe(offset)
    }

    fn select_lane(&self, offset: usize, request: &Request) -> Result<usize, Fault> {
        RamStorage::validate(request)?;
        Ok(self.bank_bytes.map_or(0, |stripe| offset / stripe % 2))
    }

    fn service_latency(&self, _at: Tick, _offset: usize, _request: &Request) -> NonZeroU64 {
        self.latency
    }

    fn complete(&mut self, _at: Tick, offset: usize, request: &Request) -> TargetCompletion {
        TargetCompletion::Respond(self.storage.access(offset, request))
    }

    fn initialize(&mut self, offset: usize, data: &[u8]) -> Result<(), String> {
        self.storage.initialize(offset, data);
        Ok(())
    }
}

struct ExitRegister {
    width: usize,
    latency: NonZeroU64,
}

impl FixedDevice for ExitRegister {
    fn select_lane(&self, offset: usize, request: &Request) -> Result<usize, Fault> {
        match &request.operation {
            Operation::Write { data } if offset == 0 && data.len() == self.width => Ok(0),
            _ => Err(Fault::InvalidMmioAccess),
        }
    }

    fn service_latency(&self, _at: Tick, _offset: usize, _request: &Request) -> NonZeroU64 {
        self.latency
    }

    fn complete(&mut self, _at: Tick, _offset: usize, request: &Request) -> TargetCompletion {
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
