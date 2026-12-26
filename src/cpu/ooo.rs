use super::predictor::{HistoryMark, Prediction, Predictor};
use super::*;
use crate::address::VirtualAddress;
use crate::machine::{Translation, Walk};
use crate::memory::access::{AccessPolicy, AccessSpan, PortAccess, ReadPolicy, WritePolicy};
use crate::memory::{Operation, ResponseResult, Source, SourceAction, SourceEvent};
use crate::observation::MemoryEffect;
use crate::riscv::{self, Access, Class, Decoded, Pending, ReturnStackAction, Step};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::num::NonZeroUsize;
use std::sync::Arc;

use super::stores::{self, Stores};

mod branch;
use branch::BranchPredictor;
mod commit;
mod data_request;
mod feedback;
mod fetch;
mod frontend;
mod fu_pool;
mod iew;
mod iq;
mod lsq;
mod mem_dep;
mod metrics;
mod recovery;
mod rename;
mod rob;
mod stages;
mod store_set;
use frontend::{FetchBuffer, FetchTarget, FetchTargetQueue, Fetched};
use fu_pool::{FuPool, MemoryAccess};
use iq::{IqClass, IqEntry, IssueQueue};
use lsq::{Lsq, MemoryKind};
use mem_dep::MemDepUnit;
#[cfg(feature = "python")]
pub(crate) use metrics::OOO_BUCKETS;
use metrics::OutOfOrderMetrics;
use recovery::Redirect;
use rob::{DynInst, ReorderBuffer};
use stages::StageQueue;
use store_set::StoreSet;

#[derive(Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct OutOfOrderConfig {
    pub fetch_depth: NonZeroUsize,
    pub fetch_buffer_bytes: NonZeroUsize,
    pub fetch_queue_entries: NonZeroUsize,
    pub fetch_width: NonZeroUsize,
    pub dispatch_width: NonZeroUsize,
    pub decode_width: NonZeroUsize,
    pub rename_width: NonZeroUsize,
    pub fetch_to_decode_delay: usize,
    pub decode_to_rename_delay: usize,
    pub rename_to_iew_delay: usize,
    pub rename_to_rob_delay: usize,
    pub iew_to_rename_delay: usize,
    pub commit_to_rename_delay: usize,
    pub commit_to_iew_delay: usize,
    pub issue_to_execute_delay: usize,
    pub iew_to_commit_delay: usize,
    pub iew_to_fetch_delay: usize,
    pub commit_to_fetch_delay: usize,
    pub decode_to_fetch_delay: usize,
    pub rename_to_decode_delay: usize,
    pub commit_to_decode_delay: usize,
    pub fetch_trap_latency: usize,
    pub trap_latency: usize,
    pub wb_width: NonZeroUsize,
    pub alu_units: NonZeroUsize,
    pub alu_latency: NonZeroUsize,
    pub alu_pipelined: bool,
    pub multiply_divide_units: NonZeroUsize,
    pub multiply_latency: NonZeroUsize,
    pub multiply_pipelined: bool,
    #[serde(deserialize_with = "OutOfOrderConfig::deserialize_divide_units")]
    pub divide_units: Option<NonZeroUsize>,
    pub divide_latency: NonZeroUsize,
    pub divide_pipelined: bool,
    pub memory_units: NonZeroUsize,
    pub cache_load_ports: NonZeroUsize,
    pub cache_store_ports: NonZeroUsize,
    pub rob_entries: NonZeroUsize,
    pub issue_queue_entries: NonZeroUsize,
    pub load_queue_entries: NonZeroUsize,
    pub store_queue_entries: NonZeroUsize,
    pub physical_registers: NonZeroUsize,
    pub issue_width: NonZeroUsize,
    pub commit_width: NonZeroUsize,
    #[serde(deserialize_with = "OutOfOrderConfig::deserialize_squash_width")]
    pub squash_width: Option<NonZeroUsize>,
    pub btb_entries: usize,
    pub direction_entries: usize,
    pub direction_predictor: DirectionPredictorKind,
    pub return_stack_entries: usize,
    pub history_bits: u8,
    pub lsq_dep_check_shift: u8,
    pub lfst_entries: NonZeroUsize,
    pub ssit_entries: NonZeroUsize,
    pub ssit_assoc: NonZeroUsize,
    pub store_set_clear_period: NonZeroUsize,
}

impl Default for OutOfOrderConfig {
    fn default() -> Self {
        Self {
            fetch_depth: NonZeroUsize::new(32).unwrap(),
            fetch_buffer_bytes: NonZeroUsize::new(64).unwrap(),
            fetch_queue_entries: NonZeroUsize::new(32).unwrap(),
            fetch_width: NonZeroUsize::new(8).unwrap(),
            decode_width: NonZeroUsize::new(8).unwrap(),
            rename_width: NonZeroUsize::new(8).unwrap(),
            dispatch_width: NonZeroUsize::new(8).unwrap(),
            issue_width: NonZeroUsize::new(8).unwrap(),
            wb_width: NonZeroUsize::new(8).unwrap(),
            commit_width: NonZeroUsize::new(8).unwrap(),
            fetch_to_decode_delay: 1,
            decode_to_rename_delay: 1,
            rename_to_iew_delay: 2,
            rename_to_rob_delay: 1,
            iew_to_rename_delay: 1,
            commit_to_rename_delay: 1,
            commit_to_iew_delay: 1,
            issue_to_execute_delay: 1,
            iew_to_commit_delay: 1,
            iew_to_fetch_delay: 1,
            commit_to_fetch_delay: 1,
            decode_to_fetch_delay: 1,
            rename_to_decode_delay: 1,
            commit_to_decode_delay: 1,
            trap_latency: 13,
            fetch_trap_latency: 1,
            alu_units: NonZeroUsize::new(6).unwrap(),
            multiply_divide_units: NonZeroUsize::new(2).unwrap(),
            multiply_latency: NonZeroUsize::new(3).unwrap(),
            divide_latency: NonZeroUsize::new(20).unwrap(),
            memory_units: NonZeroUsize::new(4).unwrap(),
            rob_entries: NonZeroUsize::new(192).unwrap(),
            issue_queue_entries: NonZeroUsize::new(64).unwrap(),
            load_queue_entries: NonZeroUsize::new(32).unwrap(),
            store_queue_entries: NonZeroUsize::new(32).unwrap(),
            physical_registers: NonZeroUsize::new(256).unwrap(),
            btb_entries: 4096,
            direction_entries: 8192,
            direction_predictor: DirectionPredictorKind::Tournament,
            return_stack_entries: 16,
            history_bits: 13,
            lsq_dep_check_shift: 4,
            ..Self::minimal()
        }
    }
}

impl OutOfOrderConfig {
    pub(crate) fn minimal() -> Self {
        Self {
            fetch_depth: NonZeroUsize::new(2).unwrap(),
            fetch_buffer_bytes: NonZeroUsize::new(16).unwrap(),
            fetch_queue_entries: NonZeroUsize::new(16).unwrap(),
            fetch_width: NonZeroUsize::new(1).unwrap(),
            dispatch_width: NonZeroUsize::new(1).unwrap(),
            decode_width: NonZeroUsize::new(1).unwrap(),
            rename_width: NonZeroUsize::new(1).unwrap(),
            fetch_to_decode_delay: 0,
            decode_to_rename_delay: 0,
            rename_to_iew_delay: 0,
            rename_to_rob_delay: 0,
            iew_to_rename_delay: 0,
            commit_to_rename_delay: 0,
            commit_to_iew_delay: 0,
            issue_to_execute_delay: 0,
            iew_to_commit_delay: 0,
            iew_to_fetch_delay: 0,
            commit_to_fetch_delay: 0,
            decode_to_fetch_delay: 1,
            rename_to_decode_delay: 1,
            commit_to_decode_delay: 0,
            fetch_trap_latency: 0,
            trap_latency: 0,
            wb_width: NonZeroUsize::new(2).unwrap(),
            alu_units: NonZeroUsize::new(2).unwrap(),
            alu_latency: NonZeroUsize::new(1).unwrap(),
            alu_pipelined: true,
            multiply_divide_units: NonZeroUsize::new(1).unwrap(),
            multiply_latency: NonZeroUsize::new(1).unwrap(),
            multiply_pipelined: true,
            divide_units: None,
            divide_latency: NonZeroUsize::new(1).unwrap(),
            divide_pipelined: false,
            memory_units: NonZeroUsize::new(2).unwrap(),
            cache_load_ports: NonZeroUsize::new(200).unwrap(),
            cache_store_ports: NonZeroUsize::new(200).unwrap(),
            rob_entries: NonZeroUsize::new(16).unwrap(),
            issue_queue_entries: NonZeroUsize::new(16).unwrap(),
            load_queue_entries: NonZeroUsize::new(16).unwrap(),
            store_queue_entries: NonZeroUsize::new(16).unwrap(),
            physical_registers: NonZeroUsize::new(64).unwrap(),
            issue_width: NonZeroUsize::new(2).unwrap(),
            commit_width: NonZeroUsize::new(2).unwrap(),
            squash_width: None,
            btb_entries: 0,
            direction_entries: 0,
            direction_predictor: DirectionPredictorKind::Gshare,
            return_stack_entries: 0,
            history_bits: 0,
            lsq_dep_check_shift: 0,
            lfst_entries: NonZeroUsize::new(1024).unwrap(),
            ssit_entries: NonZeroUsize::new(1024).unwrap(),
            ssit_assoc: NonZeroUsize::new(1).unwrap(),
            store_set_clear_period: NonZeroUsize::new(250_000).unwrap(),
        }
    }

    fn deserialize_divide_units<'de, D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<NonZeroUsize>, D::Error> {
        Self::optional_count(deserializer, "divide_units")
    }

    fn deserialize_squash_width<'de, D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<NonZeroUsize>, D::Error> {
        Self::optional_count(deserializer, "squash_width")
    }

    fn optional_count<'de, D: serde::Deserializer<'de>>(
        deserializer: D,
        field: &'static str,
    ) -> Result<Option<NonZeroUsize>, D::Error> {
        use serde::Deserialize;
        Option::<usize>::deserialize(deserializer)?
            .map(|width| {
                NonZeroUsize::new(width)
                    .ok_or_else(|| serde::de::Error::custom(format!("{field} must be positive")))
            })
            .transpose()
    }

    pub(crate) fn validate(&self, period: u64) -> Result<(), &'static str> {
        for (cycles, field) in [
            (self.alu_latency.get(), "alu_latency"),
            (self.multiply_latency.get(), "multiply_latency"),
            (self.divide_latency.get(), "divide_latency"),
            (self.fetch_to_decode_delay, "fetch_to_decode_delay"),
            (self.decode_to_rename_delay, "decode_to_rename_delay"),
            (self.rename_to_iew_delay, "rename_to_iew_delay"),
            (self.rename_to_rob_delay, "rename_to_rob_delay"),
            (self.iew_to_rename_delay, "iew_to_rename_delay"),
            (self.commit_to_rename_delay, "commit_to_rename_delay"),
            (self.commit_to_iew_delay, "commit_to_iew_delay"),
            (self.issue_to_execute_delay, "issue_to_execute_delay"),
            (self.iew_to_commit_delay, "iew_to_commit_delay"),
            (self.iew_to_fetch_delay, "iew_to_fetch_delay"),
            (self.commit_to_fetch_delay, "commit_to_fetch_delay"),
            (self.decode_to_fetch_delay, "decode_to_fetch_delay"),
            (self.rename_to_decode_delay, "rename_to_decode_delay"),
            (self.commit_to_decode_delay, "commit_to_decode_delay"),
            (self.trap_latency, "trap_latency"),
            (self.fetch_trap_latency, "fetch_trap_latency"),
        ] {
            if period.checked_mul(cycles as u64).is_none() {
                return Err(field);
            }
        }
        self.request_window()?;
        if self.physical_registers.get() <= 32 {
            return Err("physical_registers must exceed the 32 architectural registers");
        }
        if self.fetch_buffer_bytes.get() < 4 {
            return Err("fetch_buffer_bytes must hold at least one instruction");
        }
        if self.history_bits > 32 {
            return Err("history_bits must be at most 32");
        }
        if self.direction_entries == 0 && self.history_bits != 0 {
            return Err("history_bits requires a direction table");
        }
        if self.history_bits != 0
            && matches!(
                self.direction_predictor,
                DirectionPredictorKind::Static | DirectionPredictorKind::Bimodal
            )
        {
            return Err("history_bits requires gshare or tournament");
        }
        if self.lsq_dep_check_shift >= 64 {
            return Err("lsq_dep_check_shift must be at most 63");
        }
        if !self.lfst_entries.is_power_of_two() {
            return Err("lfst_entries must be a power of two");
        }
        if !self.ssit_entries.is_power_of_two() {
            return Err("ssit_entries must be a power of two");
        }
        if !self
            .ssit_entries
            .get()
            .is_multiple_of(self.ssit_assoc.get())
        {
            return Err("ssit_entries must be divisible by ssit_assoc");
        }
        Ok(())
    }

    pub(crate) fn request_window(&self) -> Result<NonZeroUsize, &'static str> {
        self.rob_entries
            .checked_add(1)
            .and_then(|window| window.checked_add(self.store_queue_entries.get()))
            .ok_or("CPU request window overflow")
    }

    pub(crate) fn dispatch_queue_entries(&self) -> usize {
        self.rename_width
            .get()
            .saturating_mul(self.rename_to_iew_delay.saturating_add(1))
            .max(1)
    }
}

#[derive(Clone, Copy)]
struct TrainingData {
    prediction: Prediction,
    taken: bool,
    conditional: bool,
    return_action: ReturnStackAction,
}

#[derive(Clone)]
struct DecodedFetch {
    pc: u64,
    prediction: Prediction,
    word: u32,
    fault: Option<Fault>,
    instruction: Option<Decoded>,
    history_before: HistoryMark,
}

struct FetchPending {
    id: Option<u64>,
    pc: u64,
    generation: u64,
    walk: Option<Walk>,
    size: usize,
    fault_due: Option<u64>,
    result: Option<Vec<Fetched>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CommitGate {
    Open,
    AwaitDispatch,
    AwaitCommit(u64),
    Authorized(u64),
}

impl CommitGate {
    fn allows(self, at: u64) -> bool {
        match self {
            Self::Open => true,
            Self::Authorized(due) => at >= due,
            Self::AwaitDispatch | Self::AwaitCommit(_) => false,
        }
    }
}

struct MemoryDispatch {
    seq: u64,
    pc: u64,
    word: u32,
    kind: MemoryKind,
    sources: [Option<usize>; 2],
}

enum DispatchEntry {
    Iq(IqEntry),
    Memory(MemoryDispatch),
}

impl DispatchEntry {
    fn seq(&self) -> u64 {
        match self {
            Self::Iq(entry) => entry.seq,
            Self::Memory(entry) => entry.seq,
        }
    }

    fn sources(&self) -> [Option<usize>; 2] {
        match self {
            Self::Iq(entry) => entry.sources,
            Self::Memory(entry) => entry.sources,
        }
    }
}

struct PendingWriteback {
    commit: riscv::Commit,
    fault: Option<Fault>,
    effect: Option<MemoryEffect>,
    exit_code: Option<u64>,
}

pub(crate) struct OutOfOrderCore {
    arch: ArchState,
    cycle: crate::clock::CpuClock,
    config: OutOfOrderConfig,
    requests: Requests,
    timing: Timing,
    metrics: OutOfOrderMetrics,
    last_event: Option<u64>,
    predictor: Predictor,
    committed_history: u64,
    lifecycle: CpuLifecycle,
    decode_to_fetch: stages::Backpressure,
    rename_to_decode: stages::Backpressure,
    serial_pending: bool,
    fetch_pc: u64,
    fetch_queue: StageQueue<Fetched>,
    decode_queue: StageQueue<DecodedFetch>,
    fetch_buffer: FetchBuffer,
    ftq: FetchTargetQueue,
    fetch_generation: u64,
    fetch_pending: VecDeque<FetchPending>,
    fetch_withdrawals: Vec<u64>,
    cancelled_requests: BTreeMap<u64, Option<Walk>>,
    fetch_lookup_ready: Option<u64>,
    fetch_hold_until: u64,
    trap_ready_at: Option<u64>,
    rename: rename::RenameState,
    feedback: feedback::Feedback,
    rob: ReorderBuffer,
    recovery: recovery::Recovery,
    iq: IssueQueue,
    dispatch_queue: StageQueue<DispatchEntry>,
    executing: VecDeque<iew::Execution>,
    data_requests: data_request::DataRequests,
    ports: data_request::PortPressure,
    pending_writebacks: stages::TimeBuffer<(u64, PendingWriteback)>,
    fu_pool: FuPool,
    pending_sync: Option<(u64, u64)>,
    stores: Stores,
    lsq: Lsq,
    mem_dep: MemDepUnit,
    exit: Option<u64>,
    roi_boundary: Option<(bool, crate::memory::Counters)>,
    access: Option<Arc<PortAccess>>,
    instruction_access: Option<Arc<PortAccess>>,
}

impl OutOfOrderCore {
    pub(crate) fn configured(
        arch: ArchState,
        cycle: crate::clock::CpuClock,
        config: OutOfOrderConfig,
    ) -> Self {
        let period = cycle.period().0;
        let mut core = Self {
            lifecycle: CpuLifecycle::default(),
            fetch_pc: arch.pc,
            arch,
            cycle,
            config,
            requests: Requests::default(),
            timing: Timing::default(),
            metrics: OutOfOrderMetrics::default(),
            last_event: None,
            predictor: Predictor::ooo(
                config.direction_predictor,
                config.btb_entries,
                config.direction_entries,
                config.history_bits,
                config.return_stack_entries,
            ),
            committed_history: 0,
            decode_to_fetch: stages::Backpressure::default(),
            rename_to_decode: stages::Backpressure::default(),
            serial_pending: false,
            fetch_queue: StageQueue::new(
                period.saturating_mul(config.fetch_to_decode_delay as u64),
                config.fetch_queue_entries.get(),
            ),
            decode_queue: StageQueue::new(
                period.saturating_mul(config.decode_to_rename_delay as u64),
                config.fetch_depth.get(),
            ),
            fetch_buffer: FetchBuffer::new(config.fetch_buffer_bytes.get()),
            ftq: FetchTargetQueue::new(config.fetch_depth.get()),
            fetch_generation: 0,
            fetch_pending: VecDeque::new(),
            fetch_withdrawals: Vec::new(),
            cancelled_requests: BTreeMap::new(),
            fetch_lookup_ready: None,
            fetch_hold_until: 0,
            trap_ready_at: None,
            rename: rename::RenameState::default(),
            feedback: feedback::Feedback::default(),
            rob: ReorderBuffer::default(),
            recovery: recovery::Recovery::default(),
            iq: IssueQueue::new(),
            dispatch_queue: StageQueue::new(
                period.saturating_mul(config.rename_to_iew_delay as u64),
                config.dispatch_queue_entries(),
            ),
            executing: VecDeque::new(),
            data_requests: Default::default(),
            ports: Default::default(),
            pending_writebacks: stages::TimeBuffer::default(),
            fu_pool: FuPool::new(&config, period),
            pending_sync: None,
            stores: Stores::default(),
            lsq: Lsq::new(
                config.load_queue_entries.get(),
                config.store_queue_entries.get(),
            ),
            mem_dep: MemDepUnit::new(StoreSet::new(
                config.lfst_entries.get(),
                config.ssit_entries.get(),
                config.ssit_assoc.get(),
                config.store_set_clear_period.get(),
            )),
            exit: None,
            roi_boundary: None,
            access: None,
            instruction_access: None,
        };
        core.reset_window();
        core
    }

    pub(crate) fn with_access(
        mut self,
        access: Arc<PortAccess>,
        fetch: Arc<PortAccess>,
        data_port: Option<crate::memory::SourceId>,
    ) -> Self {
        self.ports.data_port = data_port;
        self.access = Some(access);
        self.instruction_access = Some(fetch);
        self
    }

    fn access_policy(
        &self,
        physical: crate::address::PhysicalAddress,
        size: usize,
    ) -> AccessPolicy {
        let Some(access) = &self.access else {
            return AccessPolicy {
                read: ReadPolicy::Forward,
                write: WritePolicy::Buffered,
            };
        };
        AccessSpan::new(physical, size)
            .map(|span| access.policy(span))
            .unwrap_or_default()
    }

    fn reset_predictor(&mut self) {
        self.predictor.reset();
        self.committed_history = 0;
    }

    fn clear_frontend(&mut self) {
        self.clear_decode();
        self.clear_fetch();
    }

    fn clear_decode(&mut self) {
        self.decode_queue.clear();
        self.rename_to_decode = stages::Backpressure::default();
    }

    fn clear_fetch(&mut self) {
        self.decode_to_fetch = stages::Backpressure::default();
        self.fetch_queue.clear();
        self.fetch_buffer.clear();
        self.ftq.clear();
        self.fetch_generation = self.fetch_generation.wrapping_add(1);
        self.fetch_lookup_ready = None;
    }

    fn reset_window(&mut self) {
        self.recovery = recovery::Recovery::default();
        self.predictor.rewind_all(self.committed_history);
        self.mem_dep.clear_inflight();
        self.executing.clear();
        self.pending_writebacks.clear();
        self.fu_pool.begin_cycle();
        self.rob.clear();
        self.iq.clear();
        self.dispatch_queue.clear();
        self.lsq.clear();
        debug_assert!(!self.data_requests.has_transfer());
        self.pending_sync = None;
        self.serial_pending = false;
        self.discard_fetch_pending();
        self.clear_frontend();
        self.fetch_pc = self.arch.pc;
        self.fetch_hold_until = 0;
        self.rename =
            rename::RenameState::new(self.config.physical_registers.get(), &self.arch.registers);
    }

    fn queued_memory(&self, kind: MemoryKind) -> usize {
        self.dispatch_queue.count_where(
            |entry| matches!(entry, DispatchEntry::Memory(entry) if entry.kind.queue() == kind),
        )
    }

    fn store_queue_used(&self) -> usize {
        self.queued_memory(MemoryKind::Store) + self.lsq.len_stores() + self.stores.len()
    }

    fn request_slot_available(&self) -> bool {
        let fetch = self
            .fetch_pending
            .front()
            .is_some_and(|pending| pending.id.is_some());
        self.data_requests.len() + self.cancelled_requests.len() + usize::from(fetch)
            <= self.config.rob_entries.get()
    }

    fn decode_step(&mut self, at: u64) {
        let due = self.after(at, self.config.decode_to_fetch_delay);
        if self.rename_to_decode.blocked(at) {
            self.decode_to_fetch.report(due, true);
            self.metrics.decode_blocked_cycles += u64::from(self.fetch_queue.front_ready(at));
            return;
        }
        for _ in 0..self.config.decode_width.get() {
            if !self.decode_queue.has_space() {
                self.metrics.decode_blocked_cycles += u64::from(self.fetch_queue.front_ready(at));
                break;
            }
            let Some(fetched) = self.fetch_queue.pop_ready(at) else {
                break;
            };
            self.metrics.decoded += 1;
            let (word, fault, instruction) = match fetched.word {
                Ok(word) => (word, None, Some(Decoded::new(word))),
                Err(fault) => (0, Some(fault), None),
            };
            let mut prediction = fetched.prediction;
            if let Some(inst) = &instruction
                && (inst.class == Class::Jal || prediction.taken)
                && let Some(target) = inst.direct_target(fetched.pc)
                && target != prediction.next
                && riscv::fetch_address(target).is_ok()
            {
                prediction.next = target;
                prediction.taken = true;
                self.timing.redirects += 1;
                self.metrics.branch_redirects += 1;
                self.predictor.redirect_control(
                    fetched.history_before,
                    fetched.pc,
                    target,
                    true,
                    inst,
                );
                self.discard_fetch_pending();
                self.clear_fetch();
                self.fetch_pc = target;
                self.fetch_hold_until = self.after(due, 1);
            }
            assert!(
                self.decode_queue.push(
                    at,
                    DecodedFetch {
                        pc: fetched.pc,
                        prediction,
                        word,
                        fault,
                        instruction,
                        history_before: fetched.history_before,
                    },
                ),
                "decode stage queue capacity"
            );
        }
        self.decode_to_fetch
            .report(due, self.fetch_queue.has_backlog());
    }

    fn rename_step(&mut self, at: u64) {
        self.decode_queue.advance(at);
        let arrives_at = self.after(at, self.config.rename_to_rob_delay);
        let limit = self.config.rename_width.get();
        let mut renamed = 0;
        while renamed < limit {
            if self.lifecycle.stopped() || self.serial_pending {
                break;
            }
            if self.rename_rob() >= self.config.rob_entries.get() {
                self.metrics.rob_full_cycles += 1;
                break;
            }
            if self.decode_queue.is_empty() {
                if renamed == 0 {
                    self.metrics.fetch_queue_empty_cycles += 1;
                }
                break;
            }
            if !self.decode_queue.front_ready(at) {
                break;
            }
            let fetched = self.decode_queue.front(at).unwrap().clone();
            if let Some(fault) = fetched.fault.clone() {
                self.metrics.dispatched += 1;
                self.decode_queue.pop_ready(at);
                let mut inst = DynInst::new(fetched.pc, 0, arrives_at, fetched.history_before);
                inst.make_ready();
                inst.fault = Some(fault);
                self.rob.insert(inst);
                renamed += 1;
                continue;
            }
            let word = fetched.word;
            let instruction = fetched.instruction.as_ref().expect("decoded instruction");
            let fence = instruction.fence();
            let class = instruction.class;
            let serializing = class == Class::System
                || word & 0x7f == 0x73
                || (self.arch.experiment.is_some() && crate::m5::Operation::decode(word).is_some());
            let atomic = instruction.atomic_kind();
            let atomic_memory = atomic.is_some();
            let memory = match class {
                Class::Load => Some(MemoryKind::Load),
                Class::Store => Some(MemoryKind::Store),
                _ => atomic.map(|kind| match kind {
                    crate::memory::AtomicKind::LoadReserved => MemoryKind::LoadReserved,
                    _ => MemoryKind::Atomic,
                }),
            };
            if !self.dispatch_queue.has_space() {
                self.metrics.dispatch_full_cycles += 1;
                break;
            }
            if let Some(kind) = memory {
                if kind.queue() == MemoryKind::Load
                    && self.rename_lq() >= self.config.load_queue_entries.get()
                {
                    self.metrics.load_queue_full_cycles += 1;
                    break;
                }
                if kind.queue() == MemoryKind::Store
                    && self.rename_sq() >= self.config.store_queue_entries.get()
                {
                    self.metrics.store_queue_full_cycles += 1;
                    break;
                }
            }
            if self.rename_iq() >= self.config.issue_queue_entries.get() {
                self.metrics.issue_queue_full_cycles += 1;
                break;
            }
            let destination = if serializing {
                None
            } else {
                instruction.destination()
            };
            let seq = self.rob.next_seq();
            let Some((source_phys, rd_phys)) =
                self.rename.rename(seq, instruction.sources, destination)
            else {
                self.metrics.physical_register_full_cycles += 1;
                break;
            };
            self.metrics.dispatched += 1;
            self.decode_queue.pop_ready(at);
            let mut inst = DynInst::new(fetched.pc, word, arrives_at, fetched.history_before);
            inst.rd_phys = rd_phys;
            inst.serializing = serializing;
            inst.memory_barrier = atomic_memory || fence;
            if inst.memory_barrier || serializing {
                inst.gate = CommitGate::AwaitDispatch;
            }
            self.rob.insert(inst);
            let entry = if let Some(kind) = memory {
                DispatchEntry::Memory(MemoryDispatch {
                    seq,
                    pc: fetched.pc,
                    word,
                    kind,
                    sources: source_phys,
                })
            } else {
                debug_assert!(IqClass::classify(class, atomic_memory).is_some());
                DispatchEntry::Iq(IqEntry {
                    seq,
                    pc: fetched.pc,
                    word,
                    class,
                    sources: source_phys,
                    prediction: fetched.prediction,
                })
            };
            assert!(
                self.dispatch_queue.push(at, entry),
                "dispatch queue capacity"
            );
            renamed += 1;
            if serializing {
                self.serial_pending = true;
                self.clear_frontend();
                break;
            }
        }
    }

    fn memory_order_violation(
        &mut self,
        store_seq: u64,
        store_pc: u64,
        address: VirtualAddress,
        size: usize,
        at: u64,
    ) {
        let Some((victim, load_pc)) =
            self.lsq
                .violation(store_seq, address, size, self.config.lsq_dep_check_shift)
        else {
            return;
        };
        self.replay_load(victim, at, Some((store_pc, load_pc)));
    }

    fn complete_register(
        &mut self,
        at: u64,
        seq: u64,
        commit: &riscv::Commit,
        fault: Option<Fault>,
    ) {
        let delay = self.config.iew_to_commit_delay;
        let due = self.after(at, delay);
        let Some(entry) = self.rob.complete(seq, at, due) else {
            return;
        };
        if let Some(fault) = fault {
            entry.fault = Some(fault);
            return;
        }
        if let Some(phys) = entry.rd_phys
            && let Some((_, value)) = commit.register_write
        {
            self.rename.writeback(phys, value);
            self.iq.wake(phys);
        }
        entry.commit = Some(commit.clone());
    }

    fn execute_entry(
        &mut self,
        at: u64,
        entry: IqEntry,
        operands: [u64; 2],
        latency: usize,
    ) -> Result<(), Fault> {
        if let Some(rob) = self.rob.get_mut(&entry.seq)
            && rob.serializing
        {
            rob.gate = CommitGate::Open;
            return Ok(());
        }
        let instruction = Decoded::new(entry.word);
        let result = instruction.execute(entry.pc, operands);
        match result {
            Ok(Step::Commit(commit)) => {
                self.timing.branches += u64::from(entry.class.control());
                let taken = instruction.branch_taken(operands).unwrap_or(true);
                let training = entry.class.control().then(|| {
                    let conditional = entry.class == Class::Branch;
                    TrainingData {
                        prediction: entry.prediction,
                        taken,
                        conditional,
                        return_action: instruction.return_stack_action(),
                    }
                });
                if let Some(t) = &training
                    && let Some(rob) = self.rob.get_mut(&entry.seq)
                {
                    rob.training = Some(*t);
                    if commit.next_pc == entry.prediction.next && taken != entry.prediction.taken {
                        self.predictor.correct_direction(rob.fetch_history, taken);
                    }
                }
                if entry.class.control() && commit.next_pc != entry.prediction.next {
                    self.timing.redirects += 1;
                    self.metrics.branch_redirects += 1;
                    self.redirect(
                        entry.seq,
                        Redirect::Branch {
                            target: commit.next_pc,
                        },
                        at,
                    );
                }
                self.schedule_writeback(
                    at,
                    entry.seq,
                    PendingWriteback {
                        commit,
                        fault: None,
                        effect: None,
                        exit_code: None,
                    },
                    latency,
                );
            }
            Ok(Step::Memory(_)) => unreachable!("memory entries are issued separately"),
            Err(fault) => {
                let fault = isa_fault(fault, None);
                self.schedule_writeback(
                    at,
                    entry.seq,
                    PendingWriteback {
                        commit: riscv::Commit {
                            pc: entry.pc,
                            instruction: entry.word,
                            next_pc: entry.pc,
                            register_write: None,
                        },
                        fault: Some(fault),
                        effect: None,
                        exit_code: None,
                    },
                    latency,
                );
            }
        }
        Ok(())
    }

    fn after_commit_authorization(&self, at: u64) -> u64 {
        let delay = self.config.commit_to_iew_delay;
        if delay == 0 {
            at
        } else {
            self.after(at, delay.saturating_add(1))
        }
    }

    fn next_store_writeback(&self) -> Option<u64> {
        Some(self.after_commit_authorization(self.stores.next_retired_at()?))
    }

    fn drain_buffer(&mut self, at: u64) -> Option<SourceAction> {
        if self.ports.data_blocked() {
            return None;
        }
        let (address, data) = self.stores.issue(self.requests.next_id)?;
        Some(self.requests.send(
            at,
            crate::address::PhysicalAddress(address),
            Operation::Write { data },
        ))
    }

    fn response(&mut self, at: u64, r: crate::memory::Response, actions: &mut Vec<SourceAction>) {
        if let Some(address) = self.stores.address_for(r.id) {
            if r.result == ResponseResult::WriteAck {
                self.metrics.store_writes_completed += 1;
                let before = self.stores.len();
                self.stores.acknowledge(r.id, at);
                self.report_store_release(at, before - self.stores.len());
            } else {
                actions.push(SourceAction::WriteFailure {
                    id: r.id,
                    address,
                    reason: format!("{:?}", r.result),
                });
                self.lifecycle.stop();
            }
            return;
        }
        if let Some(index) = self
            .fetch_pending
            .iter()
            .position(|pending| pending.id == Some(r.id))
        {
            let mut pending = self.fetch_pending.remove(index).unwrap();
            let mut keep = true;
            if let Some(walk) = pending.walk.take() {
                if pending.generation != self.fetch_generation || self.lifecycle.stopped() {
                    if let Some(machine) = self.arch.machine.as_mut() {
                        machine.cancel_walk(walk, Some(&r.result), at);
                    }
                    keep = false;
                } else {
                    let translation = self
                        .arch
                        .machine
                        .as_mut()
                        .unwrap()
                        .resume_walk(walk, &r.result, at);
                    keep = self.advance_fetch_translation(&mut pending, at, translation, actions);
                }
            } else if pending.generation == self.fetch_generation && !self.lifecycle.stopped() {
                pending.id = None;
                self.complete_fetch_slot(&mut pending, &r.result);
            } else {
                keep = false;
            }
            if keep {
                self.fetch_pending.insert(index, pending);
            }
            self.complete_fetches(at);
            return;
        }
        if let Some(cancelled) = self.cancelled_requests.remove(&r.id) {
            self.fetch_withdrawals.retain(|&id| id != r.id);
            if let Some(walk) = cancelled
                && let Some(machine) = self.arch.machine.as_mut()
            {
                machine.cancel_walk(walk, Some(&r.result), at);
            }
            return;
        }
        if let Some((id, seq)) = self.pending_sync
            && id == r.id
        {
            self.pending_sync = None;
            self.reset_predictor();
            self.timing.instruction_sync_completed += 1;
            if let Some(entry) = self.rob.get_mut(&seq) {
                entry.make_ready();
            }
        } else {
            self.data_response(at, r, actions);
        }
    }
}

#[derive(serde::Serialize)]
struct SnapshotRef<'a> {
    arch: &'a ArchState,
    cycle: crate::clock::CpuClock,
    config: OutOfOrderConfig,
    predictor: &'a Predictor,
    timing: &'a Timing,
    last_event: Option<u64>,
    next_request: u64,
    fetch_generation: u64,
    metrics: &'a OutOfOrderMetrics,
    store_set: &'a StoreSet,
    roi_boundary: &'a Option<(bool, crate::memory::Counters)>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Snapshot {
    arch: ArchState,
    cycle: crate::clock::CpuClock,
    config: OutOfOrderConfig,
    predictor: Predictor,
    timing: Timing,
    last_event: Option<u64>,
    next_request: u64,
    fetch_generation: u64,
    metrics: OutOfOrderMetrics,
    store_set: StoreSet,
    roi_boundary: Option<(bool, crate::memory::Counters)>,
}

impl CoreModel for OutOfOrderCore {
    fn report(&self) -> CoreReport<'_> {
        self.arch.report()
    }
}

impl crate::memory::CpuSource for OutOfOrderCore {
    fn drain_withdrawals(
        &mut self,
        at: crate::clock::Tick,
        emit: &mut dyn FnMut(u64, crate::clock::Tick),
    ) {
        for id in self.fetch_withdrawals.drain(..) {
            emit(id, at);
        }
        self.data_requests.drain_withdrawals(emit);
    }

    fn on_invalidation(
        &mut self,
        at: crate::clock::Tick,
        address: crate::address::PhysicalAddress,
        size: usize,
    ) {
        self.snoop(address, size, at.0);
    }

    fn checkpoint_ready(&self) -> bool {
        let last_event = self.last_event.unwrap_or_default();
        !self.lifecycle.stopped()
            && self.exit.is_none()
            && self.trap_ready_at.is_none()
            && self.feedback.is_empty()
            && self.rename.drained()
            && self.recovery.is_empty()
            && self.rob.is_empty()
            && self.iq.is_empty()
            && self.dispatch_queue.is_empty()
            && self.lsq.is_empty()
            && self.fetch_queue.is_empty()
            && self.decode_to_fetch.idle_at(self.after(last_event, 1))
            && self.rename_to_decode.idle_at(self.after(last_event, 1))
            && self.decode_queue.is_empty()
            && self.fetch_buffer.is_empty()
            && self.ftq.is_empty()
            && self.fetch_hold_until <= last_event
            && self.fu_pool.idle(last_event)
            && self.fetch_pending.is_empty()
            && self.fetch_withdrawals.is_empty()
            && self.cancelled_requests.is_empty()
            && self.fetch_lookup_ready.is_none()
            && self.data_requests.is_empty()
            && self.executing.is_empty()
            && self.pending_writebacks.is_empty()
            && self.pending_sync.is_none()
            && self.stores.len() == 0
            && self.mem_dep.drained()
            && !self.serial_pending
            && self.predictor.speculation_empty()
            && self.predictor.history_value() == self.committed_history
    }

    fn pause_fetch(&mut self, paused: bool) {
        self.lifecycle.pause_fetch(paused);
        if paused {
            self.fetch_lookup_ready = None;
        }
    }

    fn buffered_byte(&self, address: u64) -> Option<u8> {
        self.stores.byte(address, None)
    }

    fn buffered_writes(&self) -> (usize, Option<u64>) {
        (self.stores.outstanding(), self.stores.inflight())
    }

    fn is_buffered_write(&self, id: u64) -> bool {
        self.stores.address_for(id).is_some()
    }

    fn drain_store(&mut self, at: u64) -> Option<SourceAction> {
        self.drain_buffer(at.max(self.next_store_writeback()?))
    }

    fn save_cpu(&self) -> Result<serde_json::Value, String> {
        if !self.checkpoint_ready() {
            return Err("out-of-order pipeline has outstanding work".into());
        }
        self.arch.check_checkpoint()?;
        let snapshot = SnapshotRef {
            arch: &self.arch,
            cycle: self.cycle,
            config: self.config,
            predictor: &self.predictor,
            timing: &self.timing,
            last_event: self.last_event,
            next_request: self.requests.next_id,
            fetch_generation: self.fetch_generation,
            metrics: &self.metrics,
            store_set: self.mem_dep.predictor(),
            roi_boundary: &self.roi_boundary,
        };
        serde_json::to_value(snapshot).map_err(|error| error.to_string())
    }

    fn restore_cpu(&mut self, state: serde_json::Value) -> Result<(), String> {
        self.lifecycle.check_restore(self)?;
        let mut saved: Snapshot =
            serde_json::from_value(state).map_err(|error| error.to_string())?;
        if saved.config != self.config
            || saved.cycle != self.cycle
            || !saved.predictor.matches_ooo_config(
                self.config.direction_predictor,
                self.config.btb_entries,
                self.config.direction_entries,
                self.config.history_bits,
                self.config.return_stack_entries,
            )
        {
            return Err("out-of-order configuration mismatch".into());
        }
        saved.store_set.restore_drained(&self.config)?;
        saved
            .arch
            .rebind(&mut self.arch, saved.last_event.unwrap_or_default())?;
        let mut restored = Self::configured(saved.arch, self.cycle, self.config);
        restored.lifecycle = self.lifecycle;
        restored.requests.next_id = saved.next_request;
        restored.timing = saved.timing;
        restored.metrics = saved.metrics;
        restored.last_event = saved.last_event;
        restored.committed_history = saved.predictor.history_value();
        restored.predictor = saved.predictor;
        restored.fetch_generation = saved.fetch_generation;
        restored.mem_dep = MemDepUnit::new(saved.store_set);
        restored.roi_boundary = saved.roi_boundary;
        restored.access = self.access.clone();
        restored.instruction_access = self.instruction_access.clone();
        restored.ports.data_port = self.ports.data_port;
        *self = restored;
        Ok(())
    }

    fn next_interrupt_wake(&self, at: u64) -> Option<crate::memory::InterruptWake> {
        self.arch.machine.as_ref()?;
        self.arch.next_interrupt_wake(at, self.cycle)
    }

    fn take_roi_boundary(&mut self) -> Option<(bool, crate::memory::Counters)> {
        self.roi_boundary
            .take()
            .or_else(|| self.arch.roi_boundary.take())
    }

    fn cpu_counters(&self, at: u64) -> Result<crate::memory::Counters, String> {
        let mut counters = crate::memory::counters(&self.timing);
        self.arch.extend_counters(at, &mut counters)?;
        counters.extend(self.metrics.counters());
        Ok(counters)
    }

    fn defer_exit(&mut self, code: u64) -> bool {
        self.exit = Some(code);
        true
    }
}

impl Source for OutOfOrderCore {
    fn on_admission(
        &mut self,
        _: crate::clock::Tick,
        request: &crate::memory::Request,
        outcome: crate::memory::TargetSend,
    ) {
        if outcome == crate::memory::TargetSend::Rejected {
            self.ports.reject(request);
            return;
        }
        self.ports.release(request.id, &mut self.iq);
        match request.operation {
            Operation::Read { .. } => {
                self.metrics.loads_sent += 1;
                if !self.data_requests.admit_load(request.id) {
                    self.metrics.loads_cancelled += 1;
                }
            }
            Operation::Write { .. } if self.stores.address_for(request.id).is_some() => {
                self.metrics.store_writes_sent += 1;
            }
            _ => {}
        }
    }

    fn on_withdraw(&mut self, at: crate::clock::Tick, id: u64) {
        self.ports.release(id, &mut self.iq);
        if let Some(walk) = self
            .cancelled_requests
            .remove(&id)
            .unwrap_or_else(|| self.data_requests.withdraw(id))
            && let Some(machine) = self.arch.machine.as_mut()
        {
            machine.cancel_walk(walk, None, at.0);
        }
    }

    fn on_stop(&mut self) {
        self.lifecycle.stop();
        self.metrics.loads_cancelled += self.data_requests.stop();
        self.fetch_queue.clear();
        self.fetch_buffer.clear();
        self.ftq.clear();
    }

    fn request_window(&self) -> NonZeroUsize {
        self.config
            .request_window()
            .expect("validated request window")
    }

    fn on_event(&mut self, at: u64, event: SourceEvent) -> Vec<SourceAction> {
        let mut actions = Vec::new();
        match event {
            SourceEvent::Response(response) => {
                self.response(at, response, &mut actions);
            }
            SourceEvent::Wake if !self.lifecycle.stopped() && self.last_event != Some(at) => {
                if self.arch.waiting_for_interrupt(at) {
                    actions.push(SourceAction::WaitForInterrupt);
                    return actions;
                }
                self.last_event = Some(at);
                self.advance_feedback(at);
                self.metrics.cycles += 1;
                self.metrics.observe(
                    self.rob.resident(at),
                    self.iq_used(),
                    self.load_queue_used(),
                    self.store_queue_used(),
                    self.stores.len(),
                    self.fetch_queue.len(),
                );
                let level = self.arch.interrupt_lines(at);
                let boundary = self.arch.needs_interrupt_boundary(level);
                let drained = self.recovery.is_empty()
                    && self.rob.is_empty()
                    && !self.data_requests.has_transfer()
                    && self.pending_sync.is_none();
                let eligible = self
                    .arch
                    .machine
                    .as_ref()
                    .is_some_and(|machine| machine.interrupt_eligible(level));
                if drained && !eligible {
                    self.trap_ready_at = None;
                }
                let drain_for_interrupt =
                    boundary && (!drained || (eligible && self.trap_waiting(at)));
                if boundary && !drain_for_interrupt {
                    match self.arch.sample_interrupt(level) {
                        Ok(true) => {
                            self.reset_window();
                            self.delay_fetch_after_commit(at);
                            self.reset_predictor();
                        }
                        Ok(false) => (),
                        Err(fault) => {
                            self.lifecycle.stop();
                            actions.push(self.arch.stop_on_fault(fault));
                            return actions;
                        }
                    }
                }
                if self.config.issue_to_execute_delay == 0 {
                    let before_wb = self.iq_used();
                    self.writeback_step(at);
                    self.report_issue_completion(at, before_wb - self.iq_used());
                }
                self.receive_fetch_squash(at);
                self.fetch_step(at, &mut actions);
                if !self.receive_decode_squash(at) {
                    self.decode_step(at);
                }
                if !self.receive_rename_squash(at) && !drain_for_interrupt {
                    self.rename_step(at);
                    self.rename_to_decode.report(
                        self.after(at, self.config.rename_to_decode_delay),
                        self.decode_queue.has_backlog(),
                    );
                }
                self.rename.return_registers(at);
                let usage = self.stage_usage();
                if !self.receive_iew_squash(at) {
                    self.iew_dispatch_step(at);
                }
                if let Err(fault) = self.issue_step(at, &mut actions) {
                    self.lifecycle.stop();
                    actions.push(self.arch.stop_on_fault(fault));
                    return actions;
                }
                let before = self.metrics.committed;
                let waiting = match self.commit_step(at, &mut actions) {
                    Ok(waiting) => waiting,
                    Err(fault) => {
                        self.lifecycle.stop();
                        actions.push(self.arch.stop_on_fault(fault));
                        true
                    }
                };
                self.rob.advance(at);
                self.metrics.commit_wait_cycles +=
                    u64::from(before == self.metrics.committed && self.rob.slots_used() != 0);
                self.reclaim_step();
                if !self.rob.squashing() {
                    self.rename
                        .finish_squash(self.after(at, self.config.commit_to_rename_delay));
                }
                self.authorize_loads(at);
                if waiting && self.arch.waiting_since.is_some() {
                    self.feedback = feedback::Feedback::default();
                } else {
                    self.report_releases(at, usage);
                }
                while !self.lifecycle.stopped()
                    && self.fu_pool.store_port_available()
                    && self.next_store_writeback().is_some_and(|ready| ready <= at)
                    && let Some(action) = self.drain_buffer(at)
                {
                    self.fu_pool.use_store_port();
                    actions.push(action);
                }
                if !self.lifecycle.stopped() && !waiting {
                    match self.cycle.after_cycles(crate::clock::Tick(at), 1) {
                        Some(next) => actions.push(SourceAction::WakeAt(next.0)),
                        None => {
                            self.lifecycle.stop();
                            actions.push(SourceAction::Stop("execution tick overflow".into()));
                        }
                    }
                }
            }
            SourceEvent::Wake => (),
        }
        crate::memory::CpuSource::drain_withdrawals(
            self,
            crate::clock::Tick(at),
            &mut |id, due| {
                actions.push(if due.0 <= at {
                    SourceAction::WithdrawIfPending { id }
                } else {
                    SourceAction::WithdrawAt { id, at: due }
                });
            },
        );
        self.arch.publish_trap_actions(&mut actions);
        actions
    }
}
#[cfg(test)]
mod tests;
