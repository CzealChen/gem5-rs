pub(crate) mod access;
mod atomic;
mod data;
mod fixed;
mod mount;
mod ram;
mod store;
use atomic::StorageDomain;
pub use atomic::{AtomicKind, AtomicWidth};
pub use data::ReadData;
pub use fixed::{FixedDevice, FixedTarget};
pub use mount::{MemoryConfig, MemoryKind, MemoryMount};
pub mod bandwidth;
pub mod cache;
pub mod dram;
pub(crate) mod fabric;
#[cfg(feature = "ramulator")]
pub mod ramulator;
use crate::address::PhysicalAddress;
use crate::clock::Tick;
pub use fabric::InterconnectStats;
use std::num::NonZeroU64;

pub trait GuestMemory {
    fn contains(&self, address: PhysicalAddress, length: u64) -> bool;
    fn read(&self, address: PhysicalAddress, bytes: &mut [u8]) -> std::io::Result<()>;
    fn write(&mut self, address: PhysicalAddress, bytes: &[u8]) -> std::io::Result<()>;
}

pub type SourceId = usize;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TargetRequestId(pub u64);

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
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

    fn validate_response(&self, result: &ResponseResult) -> Result<(), String> {
        match (self, result) {
            (_, ResponseResult::Fault(_)) | (Self::Write { .. }, ResponseResult::WriteAck) => {
                Ok(())
            }
            (Self::Write { .. }, ResponseResult::ReadData(data)) => Err(format!(
                "expected write acknowledgement, received {} bytes",
                data.len()
            )),
            (_, ResponseResult::WriteAck) => Err(format!(
                "expected {} bytes, received write acknowledgement",
                self.size()
            )),
            (_, ResponseResult::ReadData(data)) if data.len() == self.size() => Ok(()),
            (_, ResponseResult::ReadData(data)) => Err(format!(
                "expected {} bytes, received {}",
                self.size(),
                data.len()
            )),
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

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Request {
    pub source: SourceId,
    pub initiator: Option<SourceId>,
    pub id: u64,
    pub address: PhysicalAddress,
    pub operation: Operation,
    #[serde(default)]
    pub priority: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Fault {
    ZeroSize,
    AddressOverflow,
    Unmapped,
    CrossesRoute,
    Misaligned,
    InvalidMmioAccess,
    RequestTooLarge,
    ExitAlreadyRequested,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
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
    ClearReservation,
    FinishInput,
    Withdraw {
        id: u64,
        output: usize,
    },
    WithdrawIfPending {
        id: u64,
    },
    WithdrawAt {
        id: u64,
        at: Tick,
    },
    CancelPending,
    Stop(String),
    Exit(u64),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ResponseAdmission {
    Accepted,
    RetryAt(crate::clock::Tick),
}

#[derive(Clone, Copy, Debug)]
pub struct ResponseOffer<'a> {
    pub request: &'a Request,
    pub result: &'a ResponseResult,
    pub retry: bool,
}

pub trait Source {
    fn try_response(&mut self, _at: Tick, _offer: ResponseOffer<'_>) -> ResponseAdmission {
        ResponseAdmission::Accepted
    }

    fn is_reactive(&self) -> bool {
        false
    }

    fn request_window(&self) -> std::num::NonZeroUsize {
        std::num::NonZeroUsize::MIN
    }

    fn output(&self, _operation: &Operation) -> usize {
        0
    }

    fn priority(&self) -> u8 {
        0
    }

    fn has_pending_work(&self) -> bool {
        false
    }

    fn on_stop(&mut self) {}

    fn on_admission(&mut self, _at: Tick, _request: &Request, _outcome: TargetSend) {}

    fn on_withdraw(&mut self, _at: Tick, _id: u64) {}

    fn on_event(&mut self, at: u64, event: SourceEvent) -> Vec<SourceAction>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum InterruptWake {
    At(Tick),
    Overflow,
}

pub trait CpuSource: Source {
    fn on_invalidation(&mut self, _at: Tick, _address: PhysicalAddress, _size: usize) {}

    fn drain_withdrawals(&mut self, _at: Tick, _emit: &mut dyn FnMut(u64, Tick)) {}

    fn checkpoint_ready(&self) -> bool {
        false
    }
    fn pause_fetch(&mut self, _paused: bool) {}

    fn save_cpu(&self) -> Result<serde_json::Value, String> {
        Err("CPU does not support checkpoints".into())
    }
    fn restore_cpu(&mut self, _state: serde_json::Value) -> Result<(), String> {
        Err("CPU does not support checkpoints".into())
    }

    fn next_interrupt_wake(&self, _at: u64) -> Option<InterruptWake> {
        None
    }

    fn buffered_byte(&self, _address: u64) -> Option<u8> {
        None
    }

    fn buffered_writes(&self) -> (usize, Option<u64>) {
        (0, None)
    }

    fn is_buffered_write(&self, id: u64) -> bool {
        self.buffered_writes().1 == Some(id)
    }

    fn drain_store(&mut self, _at: u64) -> Option<SourceAction> {
        None
    }

    fn take_roi_boundary(&mut self) -> Option<(bool, Counters)> {
        None
    }

    fn cpu_counters(&self, _at: u64) -> Result<Counters, String> {
        Ok(Counters::new())
    }

    fn defer_exit(&mut self, _code: u64) -> bool {
        false
    }
}

impl<S: Source + ?Sized> Source for &mut S {
    fn try_response(&mut self, at: Tick, offer: ResponseOffer<'_>) -> ResponseAdmission {
        (**self).try_response(at, offer)
    }

    fn is_reactive(&self) -> bool {
        (**self).is_reactive()
    }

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

    fn on_admission(&mut self, at: Tick, request: &Request, outcome: TargetSend) {
        (**self).on_admission(at, request, outcome);
    }

    fn on_withdraw(&mut self, at: Tick, id: u64) {
        (**self).on_withdraw(at, id);
    }

    fn on_event(&mut self, at: u64, event: SourceEvent) -> Vec<SourceAction> {
        (**self).on_event(at, event)
    }
}

impl<S: CpuSource + ?Sized> CpuSource for &mut S {
    fn drain_withdrawals(&mut self, at: Tick, emit: &mut dyn FnMut(u64, Tick)) {
        (**self).drain_withdrawals(at, emit);
    }

    fn on_invalidation(&mut self, at: Tick, address: PhysicalAddress, size: usize) {
        (**self).on_invalidation(at, address, size);
    }

    fn checkpoint_ready(&self) -> bool {
        (**self).checkpoint_ready()
    }
    fn pause_fetch(&mut self, paused: bool) {
        (**self).pause_fetch(paused)
    }

    fn save_cpu(&self) -> Result<serde_json::Value, String> {
        (**self).save_cpu()
    }
    fn restore_cpu(&mut self, state: serde_json::Value) -> Result<(), String> {
        (**self).restore_cpu(state)
    }

    fn next_interrupt_wake(&self, at: u64) -> Option<InterruptWake> {
        (**self).next_interrupt_wake(at)
    }

    fn buffered_byte(&self, address: u64) -> Option<u8> {
        (**self).buffered_byte(address)
    }

    fn buffered_writes(&self) -> (usize, Option<u64>) {
        (**self).buffered_writes()
    }

    fn is_buffered_write(&self, id: u64) -> bool {
        (**self).is_buffered_write(id)
    }

    fn drain_store(&mut self, at: u64) -> Option<SourceAction> {
        (**self).drain_store(at)
    }

    fn take_roi_boundary(&mut self) -> Option<(bool, Counters)> {
        (**self).take_roi_boundary()
    }

    fn cpu_counters(&self, at: u64) -> Result<Counters, String> {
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
    #[cfg(feature = "ramulator")]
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

#[derive(Clone, Copy, Debug)]
pub struct Admission<'a> {
    pub at: crate::clock::Tick,
    pub request: &'a Request,
    pub depth: usize,
    pub retry: bool,
    pub outcome: TargetSend,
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

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TargetState(TargetContents);

#[derive(serde::Serialize, serde::Deserialize)]
enum TargetContents {
    Ram(fixed::ScheduleState, store::RamImage),
    Native(Box<dram::ControllerCheckpoint>, store::RamImage),
    Device(fixed::ScheduleState, DeviceState),
}

#[derive(serde::Serialize, serde::Deserialize)]
pub enum DeviceState {
    Platform(Box<crate::devices::PlatformState>),
    Dma(Box<crate::devices::dma::DmaState>),
    Timer { compare: u64, offset: u64 },
    Console(Vec<crate::console::Byte>),
    Exit,
}

#[derive(Clone, Copy, Debug)]
pub struct Packet<'a> {
    pub id: TargetRequestId,
    pub offset: usize,
    pub request: &'a Request,
    pub depth: usize,
    pub retry: bool,
}

pub trait MemoryTarget {
    fn atomic_latency(&self) -> Option<Tick> {
        None
    }

    fn try_packet(
        &mut self,
        packet: Packet<'_>,
        ctx: &mut TargetContext,
    ) -> Result<TargetSend, String> {
        self.try_send(packet.id, packet.offset, packet.request, ctx)
    }

    fn checkpoint_source(&self) -> Option<SourceId> {
        None
    }

    fn supports_checkpoint(&self) -> bool {
        false
    }

    fn save_target(&self) -> Result<TargetState, String> {
        Err("target does not support checkpoints".into())
    }

    fn restore_target(&mut self, _state: TargetState) -> Result<(), String> {
        Err("target does not support checkpoints".into())
    }

    fn ram_slice(&self, _offset: usize, _len: usize) -> Option<&[u8]> {
        None
    }

    fn observe(&self, offset: usize) -> Option<u8> {
        self.ram_slice(offset, 1).map(|bytes| bytes[0])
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

    fn native_dram_statistics(&self) -> Option<&dram::Statistics> {
        None
    }

    fn dram_counters(&self) -> Option<Counters> {
        None
    }

    fn initialize(&mut self, _offset: usize, _data: &[u8]) -> Result<(), String> {
        Err("initialization requires a writable RAM target".into())
    }

    fn start(&mut self, _ctx: &mut TargetContext) -> Result<(), String> {
        Ok(())
    }

    fn end_drain(&mut self) {}

    fn begin_drain(&mut self, _ctx: &mut TargetContext) -> Result<(), String> {
        Ok(())
    }
}

pub type FunctionalAccess = Box<dyn FnOnce(&mut dyn GuestMemory) -> ResponseResult>;

pub enum TargetCompletion {
    Functional(FunctionalAccess),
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

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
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

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransactionState {
    Withdrawn,
    Waiting,
    Accepted,
    Completed,
    Delivered,
}

impl Transaction {
    fn response_bytes(&self) -> u64 {
        match &self.result {
            Some(ResponseResult::ReadData(data)) => data.len() as u64,
            _ => 0,
        }
    }

    fn record_attempt(&mut self, at: u64, retry: bool) {
        self.attempts.push(at);
        if retry {
            self.retries.push(at);
        }
    }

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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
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

pub use crate::sim::{Counters, Layers};
pub(crate) fn counters(stats: &impl serde::Serialize) -> Counters {
    serde_json::from_value(serde_json::to_value(stats).expect("numeric counters"))
        .expect("unsigned counter fields")
}

pub type Observations = std::collections::BTreeMap<String, Vec<(u64, u8, u8)>>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunResult {
    pub failure: Option<RunFailure>,
    pub layers: Layers,
    pub transport_totals: Layers,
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

struct ExitRegister {
    width: usize,
    latency: NonZeroU64,
}

impl FixedDevice for ExitRegister {
    fn save_device(&self) -> Result<DeviceState, String> {
        Ok(DeviceState::Exit)
    }

    fn restore_device(&mut self, state: DeviceState) -> Result<(), String> {
        match state {
            DeviceState::Exit => Ok(()),
            _ => Err("expected exit register checkpoint".into()),
        }
    }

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
pub(crate) use system::SystemState;
pub use system::{PrivateComponent, System};
