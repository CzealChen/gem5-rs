use super::predictor::{Prediction, Predictor};
use super::*;
use crate::machine::{Translation, Walk};
use crate::memory::access::{AccessPolicy, AccessSpan, PortAccess, ReadPolicy, WritePolicy};
use crate::memory::{Operation, ResponseResult, Source, SourceAction, SourceEvent};
use crate::observation::MemoryEffect;
use crate::riscv::{self, Access, Class, Decoded, Pending, ReturnStackAction, Step};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::num::NonZeroUsize;
use std::sync::Arc;

use super::stores::{self, Stores};

mod commit;
mod feedback;
mod frontend;
mod iew;
mod iq;
mod lsq;
mod metrics;
mod recovery;
mod stages;
mod store_set;
use frontend::{FetchBuffer, FetchTarget, FetchTargetQueue, Fetched};
use iq::{IqClass, IqEntry, IssueQueue};
use lsq::{DataWalk, Lsq, MemoryKind};
#[cfg(feature = "python")]
pub(crate) use metrics::OOO_BUCKETS;
use metrics::OutOfOrderMetrics;
use recovery::Redirect;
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
    pub fetch_trap_latency: usize,
    pub trap_latency: usize,
    pub wb_width: NonZeroUsize,
    pub alu_units: NonZeroUsize,
    pub alu_latency: NonZeroUsize,
    pub alu_pipelined: bool,
    pub multiply_divide_units: NonZeroUsize,
    pub multiply_latency: NonZeroUsize,
    pub multiply_pipelined: bool,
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
    pub lfst_entries: NonZeroUsize,
    pub ssit_entries: NonZeroUsize,
    pub ssit_assoc: NonZeroUsize,
    pub store_set_clear_period: NonZeroUsize,
}

impl Default for OutOfOrderConfig {
    fn default() -> Self {
        Self {
            fetch_depth: NonZeroUsize::new(32).unwrap(),
            fetch_buffer_bytes: NonZeroUsize::new(32).unwrap(),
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
            fetch_trap_latency: 0,
            trap_latency: 0,
            wb_width: NonZeroUsize::new(2).unwrap(),
            alu_units: NonZeroUsize::new(2).unwrap(),
            alu_latency: NonZeroUsize::new(1).unwrap(),
            alu_pipelined: true,
            multiply_divide_units: NonZeroUsize::new(1).unwrap(),
            multiply_latency: NonZeroUsize::new(1).unwrap(),
            multiply_pipelined: true,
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
            lfst_entries: NonZeroUsize::new(1024).unwrap(),
            ssit_entries: NonZeroUsize::new(1024).unwrap(),
            ssit_assoc: NonZeroUsize::new(1).unwrap(),
            store_set_clear_period: NonZeroUsize::new(250_000).unwrap(),
        }
    }

    fn deserialize_squash_width<'de, D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<NonZeroUsize>, D::Error> {
        use serde::Deserialize;
        Option::<usize>::deserialize(deserializer)?
            .map(|width| {
                NonZeroUsize::new(width)
                    .ok_or_else(|| serde::de::Error::custom("squash_width must be positive"))
            })
            .transpose()
    }

    pub(crate) fn validate(&self, period: u64) -> Result<(), &'static str> {
        for (cycles, field) in [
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
    branch_history: Option<u64>,
    history_before: u64,
}

struct FetchPending {
    id: Option<u64>,
    pc: u64,
    prediction: Prediction,
    generation: u64,
    walk: Option<Walk>,
    size: usize,
    fault_due: Option<u64>,
    result: Option<Vec<Fetched>>,
}

struct RobEntry {
    arrives_at: u64,
    pc: u64,
    word: u32,
    rd_arch: Option<usize>,
    rd_phys: Option<usize>,
    old_phys: Option<usize>,
    serializing: bool,
    atomic_memory: bool,
    ready: bool,
    commit: Option<riscv::Commit>,
    fault: Option<Fault>,
    effect: Option<MemoryEffect>,
    training: Option<TrainingData>,
    fetch_history: u64,
    sync_id: Option<u64>,
    exit_code: Option<u64>,
    service: Option<crate::m5::Operation>,
    clock: Option<crate::machine::ClockSample>,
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
    fn sources(&self) -> [Option<usize>; 2] {
        match self {
            Self::Iq(entry) => entry.sources,
            Self::Memory(entry) => entry.sources,
        }
    }
}

struct PendingMemory {
    seq: u64,
    pending: Pending,
    physical: crate::address::PhysicalAddress,
}

#[derive(Clone, Copy)]
enum FuKind {
    Alu,
    Multiply,
    Divide,
    MemoryLoad,
    MemoryLocal,
    MemoryStore,
    MemoryAtomic,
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
    stopped: bool,
    fetch_paused: bool,
    serial_pending: bool,
    fetch_pc: u64,
    fetch_queue: StageQueue<Fetched>,
    decode_queue: StageQueue<DecodedFetch>,
    fetch_buffer: FetchBuffer,
    ftq: FetchTargetQueue,
    fetch_generation: u64,
    fetch_pending: VecDeque<FetchPending>,
    cancelled_requests: BTreeMap<u64, Option<Walk>>,
    fetch_lookup_ready: Option<u64>,
    fetch_hold_until: u64,
    trap_ready_at: Option<u64>,
    rename_map: [usize; 32],
    phys_values: Vec<u64>,
    phys_ready: Vec<bool>,
    phys_refs: Vec<usize>,
    free_list: Vec<usize>,
    feedback: feedback::Feedback,
    rob: BTreeMap<u64, RobEntry>,
    rob_order: VecDeque<u64>,
    marked_rob: BTreeSet<u64>,
    reclaim: VecDeque<recovery::Squashed>,
    next_seq: u64,
    iq: IssueQueue,
    dispatch_queue: StageQueue<DispatchEntry>,
    completions: VecDeque<(u64, u64)>,
    executing: VecDeque<iew::Execution>,
    pending_memory: BTreeMap<u64, PendingMemory>,
    pending_writebacks: BTreeMap<(u64, u64), PendingWriteback>,
    memory_units_used: usize,
    alu_busy: Vec<u64>,
    multiply_divide_busy: Vec<u64>,
    load_ports_used: usize,
    store_ports_used: usize,
    pending_sync: Option<(u64, u64)>,
    stores: Stores,
    lsq: Lsq,
    store_set: StoreSet,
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
        let physical = config.physical_registers.get();
        let period = cycle.period().0;
        let mut core = Self {
            fetch_paused: false,
            fetch_pc: arch.pc,
            arch,
            cycle,
            config,
            requests: Requests::default(),
            timing: Timing::default(),
            metrics: OutOfOrderMetrics::default(),
            last_event: None,
            predictor: Predictor::with_kind(
                config.direction_predictor,
                config.btb_entries,
                config.direction_entries,
                config.history_bits,
                config.return_stack_entries,
            ),
            committed_history: 0,
            stopped: false,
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
            cancelled_requests: BTreeMap::new(),
            fetch_lookup_ready: None,
            fetch_hold_until: 0,
            trap_ready_at: None,
            rename_map: [0; 32],
            phys_values: vec![0; physical],
            phys_ready: vec![false; physical],
            phys_refs: vec![0; physical],
            free_list: Vec::new(),
            feedback: feedback::Feedback::default(),
            rob: BTreeMap::new(),
            rob_order: VecDeque::new(),
            marked_rob: BTreeSet::new(),
            reclaim: VecDeque::new(),
            next_seq: 0,
            iq: IssueQueue::new(),
            dispatch_queue: StageQueue::new(
                period.saturating_mul(config.rename_to_iew_delay as u64),
                config.dispatch_queue_entries(),
            ),
            completions: VecDeque::new(),
            executing: VecDeque::new(),
            pending_memory: BTreeMap::new(),
            pending_writebacks: BTreeMap::new(),
            memory_units_used: 0,
            alu_busy: vec![0; config.alu_units.get()],
            multiply_divide_busy: vec![0; config.multiply_divide_units.get()],
            load_ports_used: 0,
            store_ports_used: 0,
            pending_sync: None,
            stores: Stores::default(),
            lsq: Lsq::new(
                config.load_queue_entries.get(),
                config.store_queue_entries.get(),
            ),
            store_set: StoreSet::new(
                config.lfst_entries.get(),
                config.ssit_entries.get(),
                config.ssit_assoc.get(),
                config.store_set_clear_period.get(),
            ),
            exit: None,
            roi_boundary: None,
            access: None,
            instruction_access: None,
        };
        core.reset_window();
        core
    }

    pub(crate) fn with_access(mut self, access: Arc<PortAccess>, fetch: Arc<PortAccess>) -> Self {
        self.access = Some(access);
        self.instruction_access = Some(fetch);
        self
    }

    fn fetch_size(&self, address: crate::address::PhysicalAddress, size: usize) -> usize {
        self.instruction_access
            .as_ref()
            .map_or(size, |port| port.fetch_size(address, size))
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

    fn reset_window(&mut self) {
        self.feedback.reset_mappings();
        self.predictor.restore_history(self.committed_history);
        self.store_set.clear_inflight();
        self.completions.clear();
        self.executing.clear();
        self.pending_writebacks.clear();
        self.memory_units_used = 0;
        self.alu_busy.fill(0);
        self.multiply_divide_busy.fill(0);
        self.load_ports_used = 0;
        self.store_ports_used = 0;
        self.rob.clear();
        debug_assert!(self.marked_rob.is_empty() && self.reclaim.is_empty());
        self.rob_order.clear();
        self.iq.clear();
        self.dispatch_queue.clear();
        self.lsq.clear();
        debug_assert!(self.pending_memory.is_empty());
        self.pending_sync = None;
        self.serial_pending = false;
        self.discard_fetch_pending();
        self.fetch_queue.clear();
        self.decode_queue.clear();
        self.fetch_buffer.clear();
        self.ftq.clear();
        self.fetch_generation = self.fetch_generation.wrapping_add(1);
        self.fetch_pc = self.arch.pc;
        self.fetch_lookup_ready = None;
        self.fetch_hold_until = 0;
        let physical = self.config.physical_registers.get();
        self.phys_values = vec![0; physical];
        self.phys_ready = vec![false; physical];
        self.phys_refs = vec![0; physical];
        for register in 0..32 {
            self.rename_map[register] = register;
            self.phys_values[register] = self.arch.registers[register];
            self.phys_ready[register] = true;
            self.phys_refs[register] = 1;
        }
        self.phys_values[0] = 0;
        self.free_list = (32..physical).rev().collect();
    }

    fn release_phys(&mut self, phys: usize) {
        let refs = &mut self.phys_refs[phys];
        debug_assert!(*refs > 0);
        *refs -= 1;
        if *refs == 0 {
            self.free_list.push(phys);
        }
    }

    fn release_sources(&mut self, sources: [Option<usize>; 2]) {
        for source in sources.into_iter().flatten() {
            self.release_phys(source);
        }
    }

    fn queued_memory(&self, kind: MemoryKind) -> usize {
        self.dispatch_queue.count_where(
            |entry| matches!(entry, DispatchEntry::Memory(entry) if entry.kind == kind),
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
        self.pending_memory.len()
            + self.lsq.walk_count()
            + self.cancelled_requests.len()
            + usize::from(fetch)
            <= self.config.rob_entries.get()
    }

    fn fetch_step(&mut self, at: u64, actions: &mut Vec<SourceAction>) -> Result<(), Fault> {
        if self.stopped {
            return Ok(());
        }
        let mut budget = self.config.fetch_width.get();
        if self.deliver_fetches(at, &mut budget) {
            return Ok(());
        }
        if self.fetch_paused {
            self.metrics.fetch_paused_cycles += 1;
            return Ok(());
        }
        if self.serial_pending {
            self.metrics.serializing_cycles += 1;
            return Ok(());
        }
        if !self.reclaim.is_empty() || at < self.fetch_hold_until {
            self.metrics.restart_wait_cycles += 1;
            return Ok(());
        }
        if !self.fetch_pending.is_empty() || !self.request_slot_available() {
            self.metrics.fetch_wait_cycles += 1;
            self.metrics.fetch_walk_wait_cycles += u64::from(
                self.fetch_pending
                    .front()
                    .is_some_and(|pending| pending.walk.is_some()),
            );
            return Ok(());
        }
        let available = self.config.fetch_depth.get().saturating_sub(
            self.fetch_queue.len() + self.decode_queue.len() + self.ftq.instructions_len(),
        );
        if available == 0 || !self.ftq.has_space() {
            self.metrics.fetch_queue_full_cycles += 1;
            return Ok(());
        }
        if let Some(ready) = self.fetch_lookup_ready {
            if at < ready {
                self.metrics.fetch_lookup_wait_cycles += 1;
                return Ok(());
            }
            self.fetch_lookup_ready = None;
        } else {
            let Some(ready) = self
                .arch
                .lookup_tick(at, self.cycle, riscv::AccessKind::Fetch)
            else {
                actions.push(SourceAction::Stop("fetch lookup tick overflow".into()));
                self.stopped = true;
                return Ok(());
            };
            if at < ready {
                self.fetch_lookup_ready = Some(ready);
                self.metrics.fetch_lookup_wait_cycles += 1;
                return Ok(());
            }
        }
        let pc = self.fetch_pc;
        let max_instructions = self.config.fetch_width.get().min(available);
        let size =
            Self::fetch_block_size(pc, max_instructions, self.config.fetch_buffer_bytes.get());
        let prediction = self.predictor.lookup(pc);
        let translation = self.arch.fetch_translation(pc, at);
        if let Some(true) =
            self.begin_fetch_translation(at, pc, prediction, size, translation, actions)
        {
            self.fetch_pc = prediction.next;
        }
        self.deliver_fetches(at, &mut budget);
        Ok(())
    }

    fn deliver_fetches(&mut self, at: u64, budget: &mut usize) -> bool {
        self.complete_fetches(at);
        while *budget > 0 {
            if !self.fetch_queue.has_space() {
                break;
            }
            let fetched = {
                let Some(target) = self.ftq.front_mut() else {
                    break;
                };
                let Some(fetched) = target.instructions.pop_front() else {
                    break;
                };
                fetched
            };
            assert!(self.fetch_queue.push(at, fetched), "fetch queue capacity");
            self.metrics.fetched += 1;
            self.ftq.remove_empty_front();
            *budget -= 1;
        }
        let waiting = self
            .fetch_pending
            .front()
            .is_some_and(|pending| pending.fault_due.is_some_and(|due| at < due));
        self.metrics.fetch_trap_wait_cycles += u64::from(waiting);
        waiting
    }

    fn fetch_block_size(pc: u64, max_instructions: usize, max_buffer_bytes: usize) -> usize {
        let max_bytes = max_instructions.saturating_mul(4).min(max_buffer_bytes);
        let mut size = 4usize;
        while size <= max_bytes / 2 && pc.is_multiple_of((size * 2) as u64) {
            size *= 2;
        }
        size
    }

    fn begin_fetch_translation(
        &mut self,
        at: u64,
        pc: u64,
        prediction: Prediction,
        size: usize,
        translation: Translation,
        actions: &mut Vec<SourceAction>,
    ) -> Option<bool> {
        match translation {
            Translation::Physical(physical) => {
                let size = self.fetch_size(physical, size);
                let id = self.requests.allocate();
                actions.push(SourceAction::Send {
                    at,
                    id,
                    address: physical,
                    operation: Operation::Fetch { size },
                });
                self.fetch_pending.push_back(FetchPending {
                    fault_due: None,
                    id: Some(id),
                    pc,
                    prediction,
                    generation: self.fetch_generation,
                    walk: None,
                    size,
                    result: None,
                });
                Some(size == 4)
            }
            Translation::Fault(fault) => {
                let history_before = self.predictor.history_value();
                self.fetch_pending.push_back(FetchPending {
                    fault_due: None,
                    id: None,
                    pc,
                    prediction,
                    generation: self.fetch_generation,
                    walk: None,
                    size,
                    result: Some(vec![Fetched {
                        pc,
                        prediction,
                        word: Err(isa_fault(fault, None)),
                        branch_history: None,
                        history_before,
                    }]),
                });
                Some(true)
            }
            Translation::Walk(walk, physical, operation) => {
                let id = self.requests.allocate();
                actions.push(SourceAction::Send {
                    at,
                    id,
                    address: physical,
                    operation,
                });
                self.fetch_pending.push_back(FetchPending {
                    fault_due: None,
                    id: Some(id),
                    pc,
                    prediction,
                    generation: self.fetch_generation,
                    walk: Some(walk),
                    size,
                    result: None,
                });
                Some(false)
            }
            Translation::Busy | Translation::Stale => None,
        }
    }

    fn complete_fetches(&mut self, at: u64) {
        while let Some(pending) = self.fetch_pending.front_mut() {
            let Some(result) = &pending.result else { break };
            if result.first().is_some_and(|fetch| fetch.word.is_err()) {
                let due = pending.fault_due.get_or_insert_with(|| {
                    at.saturating_add(
                        self.cycle
                            .period()
                            .0
                            .saturating_mul(self.config.fetch_trap_latency as u64),
                    )
                });
                if at < *due {
                    break;
                }
            }
            if !self.ftq.has_space() {
                break;
            }
            let pending = self.fetch_pending.pop_front().unwrap();
            let instructions = VecDeque::from(pending.result.expect("completed fetch"));
            assert!(
                self.ftq.push(FetchTarget { instructions }),
                "fetch target queue capacity"
            );
        }
    }

    fn discard_fetch_pending(&mut self) {
        for pending in self.fetch_pending.drain(..) {
            if let Some(id) = pending.id {
                self.cancelled_requests.insert(id, pending.walk);
            }
        }
    }

    fn complete_fetch_slot(
        &mut self,
        pending: &mut FetchPending,
        result: &crate::memory::ResponseResult,
    ) {
        let (response, target) = riscv::Response::from_memory(result);
        if let riscv::Response::ReadData(bytes) = &response
            && bytes.len() >= 4
        {
            let size = if bytes.len() >= pending.size {
                pending.size
            } else {
                4
            };
            assert!(
                self.fetch_buffer.fill(pending.pc, &bytes[..size]),
                "fetch buffer capacity"
            );
            let mut fetched = Vec::with_capacity(size / 4);
            while let Some((pc, word)) = self.fetch_buffer.take_word() {
                let mut prediction = if pending.size == 4 {
                    pending.prediction
                } else {
                    self.predictor.lookup(pc)
                };
                let class = Decoded::new(word).class;
                let sequential = pc.wrapping_add(4);
                if !class.control() {
                    prediction.next = sequential;
                    prediction.taken = false;
                }
                let history_before = self.predictor.history_value();
                let branch_history = if class == Class::Branch {
                    Some(self.predictor.speculate_branch(prediction.taken))
                } else {
                    class.control().then_some(history_before)
                };
                fetched.push(Fetched {
                    pc,
                    prediction,
                    word: Ok(word),
                    branch_history,
                    history_before,
                });
                self.fetch_pc = prediction.next;
                if prediction.next != sequential {
                    self.fetch_buffer.clear();
                    break;
                }
            }
            pending.result = Some(fetched);
            return;
        }
        if pending.size > 4 {
            self.fetch_pc = pending.prediction.next;
        }
        let word =
            riscv::finish_fetch(pending.pc, response).map_err(|fault| isa_fault(fault, target));
        pending.result = Some(vec![Fetched {
            pc: pending.pc,
            prediction: pending.prediction,
            word,
            branch_history: None,
            history_before: self.predictor.history_value(),
        }]);
    }

    fn decode_step(&mut self, at: u64) {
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
            assert!(
                self.decode_queue.push(
                    at,
                    DecodedFetch {
                        pc: fetched.pc,
                        prediction: fetched.prediction,
                        word,
                        fault,
                        instruction,
                        branch_history: fetched.branch_history,
                        history_before: fetched.history_before,
                    },
                ),
                "decode stage queue capacity"
            );
        }
    }

    fn rename_step(&mut self, at: u64) {
        let arrives_at = self.after(at, self.config.rename_to_rob_delay);
        let limit = self.config.rename_width.get();
        let mut renamed = 0;
        while renamed < limit {
            if self.stopped || self.serial_pending {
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
                let seq = self.next_seq;
                self.next_seq = self.next_seq.wrapping_add(1);
                self.rob.insert(
                    seq,
                    RobEntry {
                        arrives_at,
                        pc: fetched.pc,
                        word: 0,
                        rd_arch: None,
                        rd_phys: None,
                        old_phys: None,
                        serializing: false,
                        atomic_memory: false,
                        ready: true,
                        commit: None,
                        fault: Some(fault),
                        effect: None,
                        training: None,
                        fetch_history: fetched.history_before,
                        sync_id: None,
                        exit_code: None,
                        service: None,
                        clock: None,
                    },
                );
                self.rob_order.push_back(seq);
                renamed += 1;
                continue;
            }
            let word = fetched.word;
            let instruction = fetched.instruction.as_ref().expect("decoded instruction");
            let serializing = word & 0x7f == 0x73
                || instruction.fence()
                || (self.arch.experiment.is_some() && crate::m5::Operation::decode(word).is_some());
            if serializing {
                self.metrics.dispatched += 1;
                self.decode_queue.pop_ready(at);
                let seq = self.next_seq;
                self.next_seq = self.next_seq.wrapping_add(1);
                self.rob.insert(
                    seq,
                    RobEntry {
                        arrives_at,
                        pc: fetched.pc,
                        word,
                        rd_arch: None,
                        rd_phys: None,
                        old_phys: None,
                        serializing: true,
                        atomic_memory: false,
                        ready: false,
                        commit: None,
                        fault: None,
                        effect: None,
                        training: None,
                        fetch_history: fetched.history_before,
                        sync_id: None,
                        exit_code: None,
                        service: None,
                        clock: None,
                    },
                );
                self.rob_order.push_back(seq);
                self.serial_pending = true;
                self.decode_queue.clear();
                self.fetch_queue.clear();
                self.fetch_buffer.clear();
                self.ftq.clear();
                self.fetch_generation = self.fetch_generation.wrapping_add(1);
                self.fetch_lookup_ready = None;
                break;
            }
            let class = instruction.class;
            let load = class == Class::Load;
            let store_instruction = class == Class::Store;
            let atomic_memory = instruction.atomic_kind().is_some();
            let memory = load || store_instruction || atomic_memory;
            if !self.dispatch_queue.has_space() {
                self.metrics.dispatch_full_cycles += 1;
                break;
            }
            if memory {
                if load && self.rename_lq() >= self.config.load_queue_entries.get() {
                    self.metrics.load_queue_full_cycles += 1;
                    break;
                }
                if store_instruction && self.rename_sq() >= self.config.store_queue_entries.get() {
                    self.metrics.store_queue_full_cycles += 1;
                    break;
                }
            }
            if self.rename_iq() >= self.config.issue_queue_entries.get() {
                self.metrics.issue_queue_full_cycles += 1;
                break;
            }
            let destination = instruction.destination();
            if destination.is_some() && self.free_list.is_empty() {
                self.metrics.physical_register_full_cycles += 1;
                break;
            }
            self.metrics.dispatched += 1;
            let source_arch = instruction.sources;
            let source_phys = source_arch.map(|source| {
                source
                    .filter(|register| *register != 0)
                    .map(|register| self.rename_map[register])
            });
            for source in source_phys.into_iter().flatten() {
                self.phys_refs[source] += 1;
            }
            self.decode_queue.pop_ready(at);
            let seq = self.next_seq;
            self.next_seq = self.next_seq.wrapping_add(1);
            let (rd_phys, old_phys) = match destination {
                Some(register) => {
                    let new_phys = self.free_list.pop().unwrap();
                    self.phys_ready[new_phys] = false;
                    self.phys_values[new_phys] = 0;
                    self.phys_refs[new_phys] = 1;
                    let old_phys = self.rename_map[register];
                    self.rename_map[register] = new_phys;
                    (Some(new_phys), Some(old_phys))
                }
                None => (None, None),
            };
            let branch_history = fetched.branch_history;
            self.rob.insert(
                seq,
                RobEntry {
                    arrives_at,
                    pc: fetched.pc,
                    word,
                    rd_arch: destination,
                    rd_phys,
                    old_phys,
                    serializing: false,
                    atomic_memory,
                    ready: false,
                    commit: None,
                    fault: None,
                    effect: None,
                    training: None,
                    fetch_history: fetched.history_before,
                    sync_id: None,
                    exit_code: None,
                    service: None,
                    clock: None,
                },
            );
            self.rob_order.push_back(seq);
            let entry = if memory {
                let kind = if load {
                    MemoryKind::Load
                } else if store_instruction {
                    MemoryKind::Store
                } else {
                    MemoryKind::Atomic
                };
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
                    branch_history,
                })
            };
            assert!(
                self.dispatch_queue.push(at, entry),
                "dispatch queue capacity"
            );
            renamed += 1;
        }
    }

    fn memory_order_violation(
        &mut self,
        store_seq: u64,
        store_pc: u64,
        address: u64,
        size: usize,
        at: u64,
    ) -> bool {
        let Some((victim, load_pc)) = self.lsq.violation(store_seq, address, size) else {
            return false;
        };
        self.store_set.violation(store_pc, load_pc);
        self.metrics.memory_order_violations += 1;
        self.redirect(victim, Redirect::Replay, at);
        true
    }

    fn send_memory(
        &mut self,
        at: u64,
        seq: u64,
        pending: Pending,
        physical: crate::address::PhysicalAddress,
        actions: &mut Vec<SourceAction>,
    ) {
        let action = self.requests.send_data(at, physical, &pending);
        let SourceAction::Send { id, .. } = action else {
            unreachable!();
        };
        actions.push(action);
        self.pending_memory.insert(
            id,
            PendingMemory {
                seq,
                pending,
                physical,
            },
        );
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
        let Some(entry) = self.rob.get_mut(&seq) else {
            return;
        };
        entry.ready = delay == 0;
        if delay > 0 {
            self.completions.push_back((due, seq));
        }
        if let Some(fault) = fault {
            entry.fault = Some(fault);
            return;
        }
        if let Some(phys) = entry.rd_phys
            && let Some((_, value)) = commit.register_write
        {
            self.phys_values[phys] = value;
            self.phys_ready[phys] = true;
        }
        entry.commit = Some(commit.clone());
    }

    fn acquire_fu(&mut self, kind: FuKind, at: u64) -> bool {
        let (units, pipelined, latency) = match kind {
            FuKind::Alu => (
                &mut self.alu_busy,
                self.config.alu_pipelined,
                self.config.alu_latency,
            ),
            FuKind::Multiply => (
                &mut self.multiply_divide_busy,
                self.config.multiply_pipelined,
                self.config.multiply_latency,
            ),
            FuKind::Divide => (
                &mut self.multiply_divide_busy,
                self.config.divide_pipelined,
                self.config.divide_latency,
            ),
            FuKind::MemoryLoad
            | FuKind::MemoryLocal
            | FuKind::MemoryStore
            | FuKind::MemoryAtomic => {
                let reserve_unit = self.config.issue_to_execute_delay == 0;
                if reserve_unit && self.memory_units_used >= self.config.memory_units.get() {
                    return false;
                }
                if matches!(kind, FuKind::MemoryLoad | FuKind::MemoryAtomic)
                    && self.load_ports_used >= self.config.cache_load_ports.get()
                {
                    return false;
                }
                if matches!(kind, FuKind::MemoryStore | FuKind::MemoryAtomic)
                    && self.store_ports_used >= self.config.cache_store_ports.get()
                {
                    return false;
                }
                self.memory_units_used += usize::from(reserve_unit);
                if matches!(kind, FuKind::MemoryLoad | FuKind::MemoryAtomic) {
                    self.load_ports_used += 1;
                }
                if matches!(kind, FuKind::MemoryStore | FuKind::MemoryAtomic) {
                    self.store_ports_used += 1;
                }
                return true;
            }
        };
        let Some(unit) = units.iter_mut().find(|busy| **busy <= at) else {
            return false;
        };
        let interval = if pipelined { 1 } else { latency.get() as u64 };
        *unit = at.saturating_add(self.cycle.period().0.saturating_mul(interval));
        true
    }

    fn fu_latency(&self, class: Class) -> usize {
        match class {
            Class::Multiply => self.config.multiply_latency.get(),
            Class::Divide => self.config.divide_latency.get(),
            _ => self.config.alu_latency.get(),
        }
    }

    fn schedule_writeback(
        &mut self,
        at: u64,
        seq: u64,
        writeback: PendingWriteback,
        latency: usize,
    ) {
        let ready_at = at.saturating_add(self.cycle.period().0.saturating_mul(latency as u64));
        self.pending_writebacks.insert((ready_at, seq), writeback);
    }

    fn writeback_step(&mut self, at: u64) {
        let mut written = 0;
        while written < self.config.wb_width.get() {
            let Some((&key, _)) = self.pending_writebacks.iter().next() else {
                break;
            };
            if key.0 > at {
                break;
            }
            let seq = key.1;
            let writeback = self.pending_writebacks.remove(&key).unwrap();
            if self.rob.get(&seq).is_some_and(|entry| !entry.ready) {
                let failed = writeback.fault.is_some();
                self.complete_register(at, seq, &writeback.commit, writeback.fault);
                self.lsq.complete_issue(seq);
                self.lsq.resolve_load(seq);
                if !failed && let Some(entry) = self.rob.get_mut(&seq) {
                    entry.effect = writeback.effect;
                    entry.exit_code = writeback.exit_code;
                }
                self.metrics.writebacks += 1;
                written += 1;
            }
        }
        if self
            .pending_writebacks
            .keys()
            .any(|(ready, _)| *ready <= at)
        {
            self.metrics.writeback_stalled_cycles += 1;
        }
    }

    fn execute_entry(&mut self, at: u64, entry: IqEntry, operands: [u64; 2]) -> Result<(), Fault> {
        let instruction = Decoded::new(entry.word);
        let result = instruction.execute(entry.pc, operands);
        let latency =
            self.fu_latency(entry.class) - usize::from(self.config.issue_to_execute_delay > 0);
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
                }
                let mispredict = entry.class.control() && commit.next_pc != entry.prediction.next;
                let wrong_history = entry.class == Class::Branch
                    && self.config.history_bits != 0
                    && taken != entry.prediction.taken;
                if mispredict || wrong_history {
                    self.timing.redirects += 1;
                    self.metrics.branch_redirects += 1;
                    let history = entry.branch_history.expect("control history");
                    let history = if entry.class == Class::Branch {
                        self.predictor.advance_history(history, taken)
                    } else {
                        history
                    };
                    self.redirect(
                        entry.seq,
                        Redirect::Branch {
                            target: commit.next_pc,
                            history,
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

    fn next_store_writeback(&self) -> Option<u64> {
        let retired = self.stores.next_retired_at()?;
        let delay = self.config.commit_to_iew_delay;
        Some(if delay == 0 {
            retired
        } else {
            self.after(retired, delay.saturating_add(1))
        })
    }

    fn drain_buffer(&mut self, at: u64) -> Option<SourceAction> {
        let (address, data) = self.stores.issue(self.requests.next_id)?;
        self.metrics.store_writes_sent += 1;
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
                self.stopped = true;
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
                if pending.generation != self.fetch_generation || self.stopped {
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
                    match translation {
                        Translation::Walk(next, address, operation) => {
                            let id = self.requests.allocate();
                            actions.push(SourceAction::Send {
                                at,
                                id,
                                address,
                                operation,
                            });
                            pending.id = Some(id);
                            pending.walk = Some(next);
                        }
                        Translation::Physical(address) => {
                            pending.size = self.fetch_size(address, pending.size);
                            let id = self.requests.allocate();
                            actions.push(SourceAction::Send {
                                at,
                                id,
                                address,
                                operation: Operation::Fetch { size: pending.size },
                            });
                            pending.id = Some(id);
                            if pending.size == 4 {
                                self.fetch_pc = pending.prediction.next;
                            }
                        }
                        Translation::Fault(fault) => {
                            pending.id = None;
                            let history_before = self.predictor.history_value();
                            pending.result = Some(vec![Fetched {
                                pc: pending.pc,
                                prediction: pending.prediction,
                                word: Err(isa_fault(fault, None)),
                                branch_history: None,
                                history_before,
                            }]);
                            self.fetch_pc = pending.prediction.next;
                        }
                        Translation::Busy | Translation::Stale => keep = false,
                    }
                }
            } else if pending.generation == self.fetch_generation && !self.stopped {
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
            if let Some(walk) = cancelled
                && let Some(machine) = self.arch.machine.as_mut()
            {
                machine.cancel_walk(walk, Some(&r.result), at);
            }
            return;
        }
        if let Some(DataWalk { seq, walk }) = self.lsq.take_walk(r.id) {
            let live = !self.stopped && self.lsq.is_walking(seq);
            if !live {
                if let Some(machine) = self.arch.machine.as_mut() {
                    machine.cancel_walk(walk, Some(&r.result), at);
                }
                self.lsq.set_walking(seq, false);
            } else {
                let translation = self
                    .arch
                    .machine
                    .as_mut()
                    .unwrap()
                    .resume_walk(walk, &r.result, at);
                match translation {
                    Translation::Walk(next, address, operation) => {
                        let id = self.requests.allocate();
                        actions.push(SourceAction::Send {
                            at,
                            id,
                            address,
                            operation,
                        });
                        assert!(
                            self.lsq.continue_walk(id, seq, next),
                            "walking LSQ entry missing"
                        );
                    }
                    Translation::Physical(physical) => {
                        self.lsq.set_translation(seq, Some(Ok(physical)));
                    }
                    Translation::Fault(fault) => {
                        self.lsq.set_translation(seq, Some(Err(fault)));
                    }
                    Translation::Busy | Translation::Stale => {
                        self.lsq.set_walking(seq, false);
                    }
                }
            }
            return;
        }
        if let Some(memory) = self.pending_memory.remove(&r.id) {
            if matches!(memory.pending.access(), Access::Read { .. }) {
                self.metrics.loads_completed += 1;
            }
            let (response, target) = riscv::Response::from_memory(&r.result);
            let effect = self
                .arch
                .memory_effect(&memory.pending, memory.physical, &r.result);
            let exit = self.exit.take();
            let pc = memory.pending.pc();
            let (commit, fault) = match memory.pending.complete(response) {
                Ok(commit) => (commit, None),
                Err(fault) => (
                    riscv::Commit {
                        pc,
                        instruction: 0,
                        next_pc: pc,
                        register_write: None,
                    },
                    Some(isa_fault(fault, target)),
                ),
            };
            self.schedule_writeback(
                at,
                memory.seq,
                PendingWriteback {
                    commit,
                    fault,
                    effect,
                    exit_code: exit,
                },
                0,
            );
            return;
        }
        if let Some((id, seq)) = self.pending_sync
            && id == r.id
        {
            self.pending_sync = None;
            self.reset_predictor();
            self.timing.instruction_sync_completed += 1;
            if let Some(entry) = self.rob.get_mut(&seq) {
                entry.ready = true;
            }
        }
        let _ = at;
        let _ = actions;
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
    fn checkpoint_ready(&self) -> bool {
        let last_event = self.last_event.unwrap_or_default();
        !self.stopped
            && self.exit.is_none()
            && self.trap_ready_at.is_none()
            && self.feedback.is_empty()
            && self.reclaim.is_empty()
            && self.marked_rob.is_empty()
            && self.rob.is_empty()
            && self.iq.is_empty()
            && self.dispatch_queue.is_empty()
            && self.lsq.is_empty()
            && self.fetch_queue.is_empty()
            && self.decode_queue.is_empty()
            && self.fetch_buffer.is_empty()
            && self.ftq.is_empty()
            && self.fetch_hold_until <= last_event
            && self.alu_busy.iter().all(|&busy| busy <= last_event)
            && self
                .multiply_divide_busy
                .iter()
                .all(|&busy| busy <= last_event)
            && self.fetch_pending.is_empty()
            && self.cancelled_requests.is_empty()
            && self.fetch_lookup_ready.is_none()
            && self.lsq.walk_count() == 0
            && self.pending_memory.is_empty()
            && self.completions.is_empty()
            && self.executing.is_empty()
            && self.pending_writebacks.is_empty()
            && self.pending_sync.is_none()
            && self.stores.len() == 0
            && !self.serial_pending
            && self.predictor.history_value() == self.committed_history
    }

    fn pause_fetch(&mut self, paused: bool) {
        self.fetch_paused = paused;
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
            store_set: &self.store_set,
            roi_boundary: &self.roi_boundary,
        };
        serde_json::to_value(snapshot).map_err(|error| error.to_string())
    }

    fn restore_cpu(&mut self, state: serde_json::Value) -> Result<(), String> {
        let mut saved: Snapshot =
            serde_json::from_value(state).map_err(|error| error.to_string())?;
        if saved.config != self.config
            || saved.cycle != self.cycle
            || !saved.predictor.matches_config(
                self.config.direction_predictor,
                self.config.btb_entries,
                self.config.direction_entries,
                self.config.history_bits,
                self.config.return_stack_entries,
            )
        {
            return Err("out-of-order configuration mismatch".into());
        }
        saved
            .arch
            .rebind(&mut self.arch, saved.last_event.unwrap_or_default())?;
        let mut restored = Self::configured(saved.arch, self.cycle, self.config);
        restored.requests.next_id = saved.next_request;
        restored.timing = saved.timing;
        restored.metrics = saved.metrics;
        restored.last_event = saved.last_event;
        restored.committed_history = saved.predictor.history_value();
        restored.predictor = saved.predictor;
        restored.fetch_generation = saved.fetch_generation;
        restored.store_set = saved.store_set;
        restored.roi_boundary = saved.roi_boundary;
        restored.access = self.access.clone();
        restored.instruction_access = self.instruction_access.clone();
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
    fn on_stop(&mut self) {
        self.stopped = true;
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
            SourceEvent::Wake if !self.stopped && self.last_event != Some(at) => {
                if self.arch.waiting_for_interrupt(at) {
                    actions.push(SourceAction::WaitForInterrupt);
                    return actions;
                }
                self.last_event = Some(at);
                self.advance_feedback(at);
                self.metrics.cycles += 1;
                self.metrics.observe(
                    self.resident_rob(at),
                    self.iq_used(),
                    self.load_queue_used(),
                    self.store_queue_used(),
                    self.stores.len(),
                    self.fetch_queue.len(),
                );
                let level = self.arch.interrupt_lines(at);
                let boundary = self.arch.needs_interrupt_boundary(level);
                let drained = self.reclaim.is_empty()
                    && self.marked_rob.is_empty()
                    && self.rob.is_empty()
                    && self.pending_memory.is_empty()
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
                            self.stopped = true;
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
                if let Err(fault) = self.fetch_step(at, &mut actions) {
                    self.stopped = true;
                    actions.push(self.arch.stop_on_fault(fault));
                    return actions;
                }
                self.decode_step(at);
                if !drain_for_interrupt && self.reclaim.is_empty() {
                    self.rename_step(at);
                }
                self.return_registers(at);
                let usage = self.stage_usage();
                self.iew_dispatch_step(at);
                if let Err(fault) = self.issue_step(at, &mut actions) {
                    self.stopped = true;
                    actions.push(self.arch.stop_on_fault(fault));
                    return actions;
                }
                let before = self.metrics.committed;
                let waiting = match self.commit_step(at, &mut actions) {
                    Ok(waiting) => waiting,
                    Err(fault) => {
                        self.stopped = true;
                        actions.push(self.arch.stop_on_fault(fault));
                        true
                    }
                };
                self.mark_completed(at);
                self.metrics.commit_wait_cycles +=
                    u64::from(before == self.metrics.committed && self.rob_slots_used() != 0);
                self.reclaim_step();
                self.finish_squash(at);
                self.authorize_loads(at);
                if waiting && self.arch.waiting_since.is_some() {
                    self.feedback = feedback::Feedback::default();
                } else {
                    self.report_releases(at, usage);
                }
                while !self.stopped
                    && self.store_ports_used < self.config.cache_store_ports.get()
                    && self.next_store_writeback().is_some_and(|ready| ready <= at)
                    && let Some(action) = self.drain_buffer(at)
                {
                    self.store_ports_used += 1;
                    actions.push(action);
                }
                if !self.stopped && !waiting {
                    match self.cycle.after_cycles(crate::clock::Tick(at), 1) {
                        Some(next) => actions.push(SourceAction::WakeAt(next.0)),
                        None => {
                            self.stopped = true;
                            actions.push(SourceAction::Stop("execution tick overflow".into()));
                        }
                    }
                }
            }
            SourceEvent::Wake => (),
        }
        self.arch.publish_trap_actions(&mut actions);
        actions
    }
}
#[cfg(test)]
mod tests;
