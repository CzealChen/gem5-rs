use super::predictor::{Prediction, Predictor};
use super::*;
use crate::machine::{Translation, Walk};
use crate::memory::access::{AccessPolicy, AccessSpan, PortAccess, ReadPolicy, WritePolicy};
use crate::memory::{Operation, ResponseResult, Source, SourceAction, SourceEvent};
use crate::observation::MemoryEffect;
use crate::riscv::{self, Access, Class, Decoded, Pending, ReturnStackAction, Step};
use std::collections::{BTreeMap, VecDeque};
use std::num::NonZeroUsize;
use std::sync::Arc;

use super::stores::{self, Stores};

mod frontend;
mod iew;
mod iq;
mod lsq;
mod stages;
mod store_set;
use frontend::{FetchBuffer, FetchTarget, FetchTargetQueue, Fetched};
use iq::{IqClass, IqEntry, IssueQueue};
use lsq::{DataWalk, Lsq, MemoryKind};
use stages::StageQueue;
use store_set::StoreSet;

const OOO_BUCKETS: [&str; 10] = [
    "0", "1", "2", "3", "4", "5_8", "9_16", "17_32", "33_64", "65_plus",
];

#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
pub(crate) struct OutOfOrderMetrics {
    cycles: u64,
    dispatched: u64,
    committed: u64,
    branch_redirects: u64,
    rob_full_cycles: u64,
    issue_queue_full_cycles: u64,
    load_queue_full_cycles: u64,
    store_queue_full_cycles: u64,
    physical_register_full_cycles: u64,
    fetch_wait_cycles: u64,
    fetch_walk_wait_cycles: u64,
    fetch_lookup_wait_cycles: u64,
    fetch_paused_cycles: u64,
    fetch_queue_full_cycles: u64,
    serializing_cycles: u64,
    fetch_queue_empty_cycles: u64,
    issue_idle_cycles: u64,
    issue_stalled_cycles: u64,
    memory_order_wait_events: u64,
    memory_order_violations: u64,
    fu_wait_events: u64,
    writeback_stalled_cycles: u64,
    store_set_predictions: u64,
    store_set_wait_events: u64,
    store_buffer_wait_events: u64,
    load_forwarded: u64,
    loads_sent: u64,
    loads_completed: u64,
    stores_committed: u64,
    store_writes_sent: u64,
    store_writes_completed: u64,
    rob_occupancy: [u64; 10],
    issue_queue_occupancy: [u64; 10],
    load_queue_occupancy: [u64; 10],
    store_queue_occupancy: [u64; 10],
    store_buffer_occupancy: [u64; 10],
    fetch_queue_occupancy: [u64; 10],
}

impl OutOfOrderMetrics {
    fn bucket(count: usize) -> usize {
        match count {
            0 => 0,
            1 => 1,
            2 => 2,
            3 => 3,
            4 => 4,
            5..=8 => 5,
            9..=16 => 6,
            17..=32 => 7,
            33..=64 => 8,
            _ => 9,
        }
    }

    fn observe(
        &mut self,
        rob: usize,
        issue: usize,
        loads: usize,
        stores: usize,
        store_buffer: usize,
        fetch: usize,
    ) {
        self.rob_occupancy[Self::bucket(rob)] += 1;
        self.issue_queue_occupancy[Self::bucket(issue)] += 1;
        self.load_queue_occupancy[Self::bucket(loads)] += 1;
        self.store_queue_occupancy[Self::bucket(stores)] += 1;
        self.store_buffer_occupancy[Self::bucket(store_buffer)] += 1;
        self.fetch_queue_occupancy[Self::bucket(fetch)] += 1;
    }

    pub(crate) fn counters(&self) -> crate::memory::Counters {
        let mut counters = crate::memory::Counters::new();
        let mut put = |name: &str, value: u64| {
            counters.insert(format!("ooo.{name}"), value);
        };
        put("cycles", self.cycles);
        put("dispatched", self.dispatched);
        put("committed", self.committed);
        put("branch_redirects", self.branch_redirects);
        put("rob_full_cycles", self.rob_full_cycles);
        put("issue_queue_full_cycles", self.issue_queue_full_cycles);
        put("load_queue_full_cycles", self.load_queue_full_cycles);
        put("store_queue_full_cycles", self.store_queue_full_cycles);
        put(
            "physical_register_full_cycles",
            self.physical_register_full_cycles,
        );
        put("fetch_wait_cycles", self.fetch_wait_cycles);
        put("fetch_walk_wait_cycles", self.fetch_walk_wait_cycles);
        put("fetch_lookup_wait_cycles", self.fetch_lookup_wait_cycles);
        put("fetch_paused_cycles", self.fetch_paused_cycles);
        put("fetch_queue_full_cycles", self.fetch_queue_full_cycles);
        put("serializing_cycles", self.serializing_cycles);
        put("fetch_queue_empty_cycles", self.fetch_queue_empty_cycles);
        put("issue_idle_cycles", self.issue_idle_cycles);
        put("issue_stalled_cycles", self.issue_stalled_cycles);
        put("memory_order_wait_events", self.memory_order_wait_events);
        put("memory_order_violations", self.memory_order_violations);
        put("fu_wait_events", self.fu_wait_events);
        put("writeback_stalled_cycles", self.writeback_stalled_cycles);
        put("store_set_predictions", self.store_set_predictions);
        put("store_set_wait_events", self.store_set_wait_events);
        put("store_buffer_wait_events", self.store_buffer_wait_events);
        put("load_forwarded", self.load_forwarded);
        put("loads_sent", self.loads_sent);
        put("loads_completed", self.loads_completed);
        put("stores_committed", self.stores_committed);
        put("store_writes_sent", self.store_writes_sent);
        put("store_writes_completed", self.store_writes_completed);
        for (name, counts) in [
            ("rob_occupancy", &self.rob_occupancy),
            ("issue_queue_occupancy", &self.issue_queue_occupancy),
            ("load_queue_occupancy", &self.load_queue_occupancy),
            ("store_queue_occupancy", &self.store_queue_occupancy),
            ("store_buffer_occupancy", &self.store_buffer_occupancy),
            ("fetch_queue_occupancy", &self.fetch_queue_occupancy),
        ] {
            for (bucket, value) in OOO_BUCKETS.iter().zip(counts) {
                put(&format!("{name}.{bucket}"), *value);
            }
            put(&format!("{name}_cycles"), self.cycles);
        }
        counters
    }
}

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
    pub iew_to_commit_delay: usize,
    pub iew_to_fetch_delay: usize,
    pub commit_to_fetch_delay: usize,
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
            iew_to_commit_delay: 0,
            iew_to_fetch_delay: 0,
            commit_to_fetch_delay: 0,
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
}

impl OutOfOrderConfig {
    pub(crate) fn validate(&self) -> Result<(), &'static str> {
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

    pub(crate) fn request_window(&self) -> NonZeroUsize {
        NonZeroUsize::new(self.rob_entries.get().saturating_add(2)).unwrap()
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
    result: Option<Vec<Fetched>>,
}

struct RobEntry {
    pc: u64,
    word: u32,
    rd_arch: Option<usize>,
    rd_phys: Option<usize>,
    old_phys: Option<usize>,
    serializing: bool,
    atomic_memory: bool,
    ready: bool,
    commit_visible_at: u64,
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
    stale_fetches: Vec<FetchPending>,
    fetch_lookup_ready: Option<u64>,
    fetch_hold_until: u64,
    rename_map: [usize; 32],
    phys_values: Vec<u64>,
    phys_ready: Vec<bool>,
    phys_refs: Vec<usize>,
    free_list: Vec<usize>,
    rob: BTreeMap<u64, RobEntry>,
    rob_order: VecDeque<u64>,
    next_seq: u64,
    iq: IssueQueue,
    dispatch_queue: StageQueue<DispatchEntry>,
    pending_memory: BTreeMap<u64, PendingMemory>,
    pending_writebacks: BTreeMap<(u64, u64), PendingWriteback>,
    fu_used: [usize; 3],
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
            stale_fetches: Vec::new(),
            fetch_lookup_ready: None,
            fetch_hold_until: 0,
            rename_map: [0; 32],
            phys_values: vec![0; physical],
            phys_ready: vec![false; physical],
            phys_refs: vec![0; physical],
            free_list: Vec::new(),
            rob: BTreeMap::new(),
            rob_order: VecDeque::new(),
            next_seq: 0,
            iq: IssueQueue::new(),
            dispatch_queue: StageQueue::new(
                period.saturating_mul(config.rename_to_iew_delay as u64),
                config.dispatch_queue_entries(),
            ),
            pending_memory: BTreeMap::new(),
            pending_writebacks: BTreeMap::new(),
            fu_used: [0; 3],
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
        };
        core.reset_window();
        core
    }

    pub(crate) fn with_access(mut self, access: Arc<PortAccess>) -> Self {
        self.access = Some(access);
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

    fn reset_window(&mut self) {
        self.predictor.restore_history(self.committed_history);
        self.store_set.clear_inflight();
        self.pending_writebacks.clear();
        self.fu_used = [0; 3];
        self.alu_busy.fill(0);
        self.multiply_divide_busy.fill(0);
        self.load_ports_used = 0;
        self.store_ports_used = 0;
        self.rob.clear();
        self.rob_order.clear();
        self.iq.clear();
        self.dispatch_queue.clear();
        self.lsq.clear();
        self.pending_memory.clear();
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

    fn queued_iq(&self) -> usize {
        self.dispatch_queue
            .count_where(|entry| matches!(entry, DispatchEntry::Iq(_)))
    }

    fn queued_memory(&self, kind: MemoryKind) -> usize {
        self.dispatch_queue.count_where(
            |entry| matches!(entry, DispatchEntry::Memory(entry) if entry.kind == kind),
        )
    }

    fn fetch_step(&mut self, at: u64, actions: &mut Vec<SourceAction>) -> Result<(), Fault> {
        if self.stopped {
            return Ok(());
        }
        self.drain_fetch_targets(at);
        self.complete_fetches();
        self.drain_fetch_targets(at);
        if self.fetch_paused {
            self.metrics.fetch_paused_cycles += 1;
            return Ok(());
        }
        if self.serial_pending {
            self.metrics.serializing_cycles += 1;
            return Ok(());
        }
        if at < self.fetch_hold_until {
            self.metrics.fetch_wait_cycles += 1;
            return Ok(());
        }
        if !self.fetch_pending.is_empty() {
            self.metrics.fetch_wait_cycles += 1;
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
        self.complete_fetches();
        self.drain_fetch_targets(at);
        Ok(())
    }

    fn drain_fetch_targets(&mut self, at: u64) {
        let mut delivered = 0;
        while delivered < self.config.fetch_width.get() {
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
            delivered += 1;
        }
        self.ftq.remove_empty_front();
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
                let id = self.requests.allocate();
                actions.push(SourceAction::Send {
                    at,
                    id,
                    address: physical,
                    operation: Operation::Fetch { size },
                });
                self.fetch_pending.push_back(FetchPending {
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

    fn complete_fetches(&mut self) {
        while self
            .fetch_pending
            .front()
            .is_some_and(|pending| pending.result.is_some())
            && self.ftq.has_space()
        {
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
            if pending.walk.is_some() {
                self.stale_fetches.push(pending);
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
            if pending.size > 4 && bytes.len() >= pending.size {
                assert!(
                    self.fetch_buffer.fill(pending.pc, &bytes[..pending.size]),
                    "fetch buffer capacity"
                );
                let mut fetched = Vec::with_capacity(pending.size / 4);
                let mut pc = pending.pc;
                let mut redirected = false;
                for _ in 0..pending.size / 4 {
                    let Some((word_pc, word)) = self.fetch_buffer.take_word() else {
                        break;
                    };
                    let prediction = self.predictor.lookup(word_pc);
                    let (branch_history, history_before) =
                        self.fetch_word_history(word, prediction);
                    fetched.push(Fetched {
                        pc: word_pc,
                        prediction,
                        word: Ok(word),
                        branch_history,
                        history_before,
                    });
                    if prediction.next != word_pc.wrapping_add(4) {
                        pc = prediction.next;
                        redirected = true;
                        self.fetch_buffer.clear();
                        break;
                    }
                    pc = word_pc.wrapping_add(4);
                }
                if !redirected {
                    pc = pending.pc.wrapping_add(pending.size as u64);
                }
                self.fetch_pc = pc;
                pending.result = Some(fetched);
                return;
            }
            assert!(
                self.fetch_buffer.fill(pending.pc, &bytes[..4]),
                "fetch buffer capacity"
            );
            let (_, word) = self.fetch_buffer.take_word().expect("buffered fetch word");
            if pending.size > 4 {
                self.fetch_pc = pending.prediction.next;
            }
            let (branch_history, history_before) =
                self.fetch_word_history(word, pending.prediction);
            pending.result = Some(vec![Fetched {
                pc: pending.pc,
                prediction: pending.prediction,
                word: Ok(word),
                branch_history,
                history_before,
            }]);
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

    fn fetch_word_history(&mut self, word: u32, prediction: Prediction) -> (Option<u64>, u64) {
        let history_before = self.predictor.history_value();
        let class = Decoded::new(word).class;
        let branch_history = if class.control() {
            if class == Class::Branch {
                Some(self.predictor.speculate_branch(prediction.taken))
            } else {
                Some(history_before)
            }
        } else {
            None
        };
        (branch_history, history_before)
    }

    fn decode_step(&mut self, at: u64) {
        for _ in 0..self.config.decode_width.get() {
            if !self.decode_queue.has_space() {
                break;
            }
            let Some(fetched) = self.fetch_queue.pop_ready(at) else {
                break;
            };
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

    fn dispatch_step(&mut self, at: u64, actions: &mut Vec<SourceAction>) {
        let limit = self
            .config
            .dispatch_width
            .get()
            .min(self.config.rename_width.get());
        let mut dispatched = 0;
        while dispatched < limit {
            if self.stopped || self.serial_pending {
                break;
            }
            if self.rob.len() >= self.config.rob_entries.get() {
                self.metrics.rob_full_cycles += 1;
                break;
            }
            if self.decode_queue.is_empty() {
                if dispatched == 0 {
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
                        pc: fetched.pc,
                        word: 0,
                        rd_arch: None,
                        rd_phys: None,
                        old_phys: None,
                        serializing: false,
                        atomic_memory: false,
                        ready: true,
                        commit_visible_at: 0,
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
                dispatched += 1;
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
                        pc: fetched.pc,
                        word,
                        rd_arch: None,
                        rd_phys: None,
                        old_phys: None,
                        serializing: true,
                        atomic_memory: false,
                        ready: false,
                        commit_visible_at: 0,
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
                self.metrics.issue_queue_full_cycles += 1;
                break;
            }
            if memory {
                if load
                    && self.lsq.len_loads() + self.queued_memory(MemoryKind::Load)
                        >= self.config.load_queue_entries.get()
                {
                    self.metrics.load_queue_full_cycles += 1;
                    break;
                }
                if store_instruction
                    && self.lsq.len_stores() + self.queued_memory(MemoryKind::Store)
                        >= self.config.store_queue_entries.get()
                {
                    self.metrics.store_queue_full_cycles += 1;
                    break;
                }
            } else if self.iq.len() + self.queued_iq() >= self.config.issue_queue_entries.get() {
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
                    pc: fetched.pc,
                    word,
                    rd_arch: destination,
                    rd_phys,
                    old_phys,
                    serializing: false,
                    atomic_memory,
                    ready: false,
                    commit_visible_at: 0,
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
            dispatched += 1;
        }
        let _ = actions;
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
        self.squash_from(victim, load_pc, at);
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
        let visible_at = at.saturating_add(
            self.cycle
                .period()
                .0
                .saturating_mul(self.config.iew_to_commit_delay as u64),
        );
        let Some(entry) = self.rob.get_mut(&seq) else {
            return;
        };
        entry.commit_visible_at = visible_at;
        if let Some(fault) = fault {
            entry.fault = Some(fault);
            entry.ready = true;
            return;
        }
        if let Some(phys) = entry.rd_phys
            && let Some((_, value)) = commit.register_write
        {
            self.phys_values[phys] = value;
            self.phys_ready[phys] = true;
        }
        entry.commit = Some(commit.clone());
        entry.ready = true;
    }

    fn acquire_fu(&mut self, kind: FuKind, at: u64) -> bool {
        match kind {
            FuKind::Alu => {
                if self.fu_used[0] >= self.config.alu_units.get() {
                    return false;
                }
                if !self.config.alu_pipelined {
                    let Some(unit) = self.alu_busy.iter_mut().find(|busy| **busy <= at) else {
                        return false;
                    };
                    *unit = at.saturating_add(
                        self.cycle
                            .period()
                            .0
                            .saturating_mul(self.config.alu_latency.get() as u64),
                    );
                }
                self.fu_used[0] += 1;
                true
            }
            FuKind::Multiply | FuKind::Divide => {
                let available = self
                    .multiply_divide_busy
                    .iter()
                    .filter(|&&busy| busy <= at)
                    .count();
                if self.fu_used[1] >= available {
                    return false;
                }
                let pipelined = match kind {
                    FuKind::Multiply => self.config.multiply_pipelined,
                    FuKind::Divide => self.config.divide_pipelined,
                    _ => unreachable!(),
                };
                if !pipelined {
                    let latency = match kind {
                        FuKind::Multiply => self.config.multiply_latency.get(),
                        FuKind::Divide => self.config.divide_latency.get(),
                        _ => unreachable!(),
                    };
                    let Some(unit) = self
                        .multiply_divide_busy
                        .iter_mut()
                        .find(|busy| **busy <= at)
                    else {
                        return false;
                    };
                    *unit = at.saturating_add(self.cycle.period().0.saturating_mul(latency as u64));
                }
                self.fu_used[1] += 1;
                true
            }
            FuKind::MemoryLoad | FuKind::MemoryStore | FuKind::MemoryAtomic => {
                if self.fu_used[2] >= self.config.memory_units.get() {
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
                self.fu_used[2] += 1;
                if matches!(kind, FuKind::MemoryLoad | FuKind::MemoryAtomic) {
                    self.load_ports_used += 1;
                }
                if matches!(kind, FuKind::MemoryStore | FuKind::MemoryAtomic) {
                    self.store_ports_used += 1;
                }
                true
            }
        }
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
                self.lsq.resolve_load(seq);
                if !failed && let Some(entry) = self.rob.get_mut(&seq) {
                    entry.effect = writeback.effect;
                    entry.exit_code = writeback.exit_code;
                }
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
        let latency = self.fu_latency(entry.class);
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
                    self.squash_after(entry.seq, commit.next_pc, at);
                    if let Some(before) = entry.branch_history {
                        let corrected = if entry.class == Class::Branch {
                            self.predictor.advance_history(before, taken)
                        } else {
                            before
                        };
                        self.predictor.restore_history(corrected);
                    }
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

    fn drain_buffer(&mut self, at: u64) -> Option<SourceAction> {
        if self.stores.inflight.is_some() {
            return None;
        }
        let store = self.stores.front()?.clone();
        let action = self.requests.send(
            at,
            crate::address::PhysicalAddress(store.address),
            Operation::Write {
                data: store.data.clone(),
            },
        );
        if let SourceAction::Send { id, .. } = &action {
            self.stores.inflight = Some(*id);
            self.metrics.store_writes_sent += 1;
        }
        Some(action)
    }

    fn squash_after(&mut self, seq: u64, new_pc: u64, at: u64) {
        self.squash_window(seq, false, new_pc, at);
    }

    fn squash_from(&mut self, seq: u64, new_pc: u64, at: u64) {
        self.squash_window(seq, true, new_pc, at);
    }

    fn squash_window(&mut self, seq: u64, include: bool, new_pc: u64, at: u64) {
        if include {
            let history = self.rob.get(&seq).map(|entry| entry.fetch_history);
            if let Some(history) = history {
                self.predictor.restore_history(history);
            }
        }
        self.store_set.squash(seq, include);
        for removal in self.lsq.squash(seq, include) {
            if removal.unissued {
                self.timing.discarded_fetches += 1;
            }
            self.release_sources(removal.sources);
        }
        self.discard_fetch_pending();
        for entry in self.iq.squash(seq, include) {
            self.timing.discarded_fetches += 1;
            self.release_sources(entry.sources);
        }
        for entry in self.dispatch_queue.drain() {
            self.timing.discarded_fetches += 1;
            self.release_sources(entry.sources());
        }
        let mut removed = Vec::new();
        while let Some(&back) = self.rob_order.back() {
            let keep = if include { back < seq } else { back <= seq };
            if keep {
                break;
            }
            self.rob_order.pop_back();
            removed.push(back);
        }
        for victim in removed {
            if let Some(entry) = self.rob.remove(&victim)
                && let (Some(arch), Some(old_phys)) = (entry.rd_arch, entry.old_phys)
            {
                self.rename_map[arch] = old_phys;
                if let Some(new_phys) = entry.rd_phys {
                    self.release_phys(new_phys);
                }
            }
        }
        self.pending_memory.retain(|_, memory| {
            if include {
                memory.seq < seq
            } else {
                memory.seq <= seq
            }
        });
        self.pending_writebacks.retain(
            |&(_, entry), _| {
                if include { entry < seq } else { entry <= seq }
            },
        );
        self.serial_pending = self
            .rob_order
            .iter()
            .any(|seq| self.rob.get(seq).is_some_and(|entry| entry.serializing));
        self.fetch_queue.clear();
        self.decode_queue.clear();
        self.fetch_buffer.clear();
        self.ftq.clear();
        self.dispatch_queue.clear();
        self.fetch_pc = new_pc;
        self.fetch_generation = self.fetch_generation.wrapping_add(1);
        self.fetch_lookup_ready = None;
        let hold = at.saturating_add(
            self.cycle
                .period()
                .0
                .saturating_mul(self.config.iew_to_fetch_delay as u64),
        );
        self.fetch_hold_until = self.fetch_hold_until.max(hold);
    }

    fn delay_fetch_after_commit(&mut self, at: u64) {
        let hold = at.saturating_add(
            self.cycle
                .period()
                .0
                .saturating_mul(self.config.commit_to_fetch_delay as u64),
        );
        self.fetch_hold_until = self.fetch_hold_until.max(hold);
    }

    fn commit_step(&mut self, at: u64, actions: &mut Vec<SourceAction>) -> Result<bool, Fault> {
        let mut committed = 0;
        let mut waiting_interrupt = false;
        while committed < self.config.commit_width.get() && !self.stopped {
            let Some(&seq) = self.rob_order.front() else {
                break;
            };
            let Some(mut entry) = self.rob.remove(&seq) else {
                break;
            };
            if entry.fault.is_none() && entry.serializing && !entry.ready {
                match self.serialized_commit(at, seq, &mut entry, actions)? {
                    SerializedOutcome::Pending => {
                        self.rob.insert(seq, entry);
                        break;
                    }
                    SerializedOutcome::Ready => {
                        if entry.ready {
                            // fall through to retire
                        } else {
                            self.rob.insert(seq, entry);
                            break;
                        }
                    }
                }
            }
            if entry.ready && entry.commit_visible_at > at {
                self.rob.insert(seq, entry);
                break;
            }
            if let Some(fault) = entry.fault.take() {
                self.rob_order.pop_front();
                match self.arch.handle_fault(&fault) {
                    Ok(true) => {
                        self.reset_window();
                        self.delay_fetch_after_commit(at);
                        break;
                    }
                    Ok(false) => {
                        let action = self.arch.stop_on_fault(fault);
                        self.stopped = true;
                        actions.push(action);
                        break;
                    }
                    Err(error) => {
                        let action = self.arch.stop_on_fault(error);
                        self.stopped = true;
                        actions.push(action);
                        break;
                    }
                }
            }
            if !entry.ready {
                self.rob.insert(seq, entry);
                break;
            }
            let commit = entry.commit.take().expect("ready entry has a commit");
            let effect = entry.effect.take();
            let training = entry.training;
            let exit = entry.exit_code.take();
            let serial = entry.serializing;
            let service = entry.service;
            let clock = entry.clock;
            if let Err(error) =
                self.arch
                    .retire(at, commit.clone(), effect, &self.timing, service, clock)
            {
                let action = self.arch.stop_on_fault(error);
                self.stopped = true;
                actions.push(action);
                self.rob_order.pop_front();
                break;
            }
            if let Some(training) = training {
                self.predictor.train_without_history(
                    entry.pc,
                    training.taken,
                    commit.next_pc,
                    training.conditional,
                    training.prediction,
                    training.return_action,
                );
                if training.conditional {
                    self.committed_history = self
                        .predictor
                        .advance_history(self.committed_history, training.taken);
                }
            }
            if let Some(arch) = entry.rd_arch
                && let Some(old_phys) = entry.old_phys
            {
                let _ = arch;
                self.release_phys(old_phys);
            }
            if let Some(store) = self.lsq.commit(seq) {
                self.metrics.stores_committed += 1;
                self.stores.push(at, store.physical.0, store.data);
            }
            self.rob_order.pop_front();
            if let Some((begin, mut counters)) = self.arch.roi_boundary.take() {
                counters.extend(crate::memory::counters(&self.timing));
                self.roi_boundary = Some((begin, counters));
            }
            self.metrics.committed += 1;
            committed += 1;
            if self.arch.waiting_since.is_some() {
                self.reset_window();
                self.delay_fetch_after_commit(at);
                actions.push(SourceAction::WaitForInterrupt);
                waiting_interrupt = true;
                break;
            }
            if let Some(stop) = self.arch.retirement_stop(exit) {
                self.stopped = true;
                actions.push(stop);
                if serial {
                    self.reset_window();
                }
                break;
            }
            if serial {
                self.reset_window();
                self.delay_fetch_after_commit(at);
                break;
            }
        }
        Ok(waiting_interrupt)
    }

    fn serialized_commit(
        &mut self,
        at: u64,
        seq: u64,
        entry: &mut RobEntry,
        actions: &mut Vec<SourceAction>,
    ) -> Result<SerializedOutcome, Fault> {
        let instruction = Decoded::new(entry.word);
        if (self.arch.machine.is_some() || instruction.fence()) && self.stores.len() > 0 {
            return Ok(SerializedOutcome::Pending);
        }
        if let Some(service) = crate::m5::Operation::decode(entry.word)
            && self.arch.experiment.is_some()
        {
            let commit = self.arch.service(at, entry.pc, service)?;
            entry.commit = Some(commit);
            entry.service = Some(service);
            entry.ready = true;
            return Ok(SerializedOutcome::Ready);
        }
        if instruction.instruction_fence() {
            let commit = match instruction.execute(entry.pc, [0, 0]) {
                Ok(Step::Commit(commit)) => commit,
                _ => {
                    entry.fault = Some(Fault {
                        reason: "unsupported fence instruction".into(),
                        pc: entry.pc,
                        addr: None,
                        architectural: None,
                    });
                    entry.ready = true;
                    return Ok(SerializedOutcome::Ready);
                }
            };
            if entry.sync_id.is_none() {
                let id = self.requests.allocate();
                actions.push(SourceAction::SynchronizeInstructions { id });
                self.timing.instruction_syncs += 1;
                entry.sync_id = Some(id);
                entry.commit = Some(commit);
                self.pending_sync = Some((id, seq));
                return Ok(SerializedOutcome::Pending);
            }
            return Ok(SerializedOutcome::Pending);
        }
        if entry.word & 0x7f == 0x73
            && let Some(machine) = self.arch.machine.as_ref()
        {
            let counters = self.arch.counters(at, self.cycle);
            if let Some(result) =
                machine.prepare(entry.pc, entry.word, &self.arch.registers, counters)
            {
                match result {
                    Ok(prepared) => {
                        let refetch = prepared.effect.refetch();
                        let counters = self.arch.counters(at, self.cycle);
                        let (commit, clock) =
                            prepared.commit(self.arch.machine.as_mut().unwrap(), counters);
                        let next_pc = commit.next_pc;
                        entry.commit = Some(commit);
                        entry.clock = clock;
                        entry.ready = true;
                        if refetch || next_pc != entry.pc.wrapping_add(4) {
                            self.predictor.restore_history(self.committed_history);
                        }
                        return Ok(SerializedOutcome::Ready);
                    }
                    Err(fault) => {
                        entry.fault = Some(isa_fault(fault, None));
                        entry.ready = true;
                        return Ok(SerializedOutcome::Ready);
                    }
                }
            }
        }
        let operands = instruction.read(&self.arch.registers);
        match instruction.execute(entry.pc, operands) {
            Ok(Step::Commit(commit)) => {
                entry.commit = Some(commit);
                entry.ready = true;
            }
            Ok(Step::Memory(_)) => {
                entry.fault = Some(Fault {
                    reason: "serialized instruction unexpectedly requires memory".into(),
                    pc: entry.pc,
                    addr: None,
                    architectural: None,
                });
                entry.ready = true;
            }
            Err(fault) => {
                entry.fault = Some(isa_fault(fault, None));
                entry.ready = true;
            }
        }
        Ok(SerializedOutcome::Ready)
    }

    fn response(&mut self, at: u64, r: crate::memory::Response, actions: &mut Vec<SourceAction>) {
        if self.stores.inflight == Some(r.id) {
            if r.result == ResponseResult::WriteAck {
                self.metrics.store_writes_completed += 1;
                self.stores.acknowledge(at);
                if let Some(action) = self.drain_buffer(at) {
                    actions.push(action);
                }
            } else {
                let address = self.stores.front().map_or(0, |store| store.address);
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
            self.complete_fetches();
            return;
        }
        if let Some(index) = self
            .stale_fetches
            .iter()
            .position(|pending| pending.id == Some(r.id))
        {
            let pending = self.stale_fetches.remove(index);
            if let Some(walk) = pending.walk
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

enum SerializedOutcome {
    Pending,
    Ready,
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
            && self.stale_fetches.is_empty()
            && self.fetch_lookup_ready.is_none()
            && self.lsq.walks_empty()
            && self.pending_memory.is_empty()
            && self.pending_writebacks.is_empty()
            && self.pending_sync.is_none()
            && self.stores.len() == 0
            && self.stores.inflight.is_none()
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
        (self.stores.len(), self.stores.inflight)
    }

    fn drain_store(&mut self, at: u64) -> Option<SourceAction> {
        self.drain_buffer(at)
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
        if saved.config != self.config || saved.cycle != self.cycle {
            return Err("out-of-order configuration mismatch".into());
        }
        saved
            .arch
            .rebind(&mut self.arch, saved.last_event.unwrap_or_default())?;
        let physical = self.config.physical_registers.get();
        let mut restored = Self {
            arch: saved.arch,
            cycle: self.cycle,
            config: self.config,
            requests: Requests {
                next_id: saved.next_request,
            },
            timing: saved.timing,
            metrics: saved.metrics,
            last_event: saved.last_event,
            predictor: saved.predictor,
            committed_history: 0,
            stopped: false,
            fetch_paused: false,
            serial_pending: false,
            fetch_pc: 0,
            fetch_queue: StageQueue::new(
                self.cycle
                    .period()
                    .0
                    .saturating_mul(self.config.fetch_to_decode_delay as u64),
                self.config.fetch_queue_entries.get(),
            ),
            decode_queue: StageQueue::new(
                self.cycle
                    .period()
                    .0
                    .saturating_mul(self.config.decode_to_rename_delay as u64),
                self.config.fetch_depth.get(),
            ),
            fetch_buffer: FetchBuffer::new(self.config.fetch_buffer_bytes.get()),
            ftq: FetchTargetQueue::new(self.config.fetch_depth.get()),
            fetch_generation: saved.fetch_generation,
            fetch_pending: VecDeque::new(),
            stale_fetches: Vec::new(),
            fetch_lookup_ready: None,
            fetch_hold_until: 0,
            rename_map: [0; 32],
            phys_values: vec![0; physical],
            phys_ready: vec![false; physical],
            phys_refs: vec![0; physical],
            free_list: Vec::new(),
            rob: BTreeMap::new(),
            rob_order: VecDeque::new(),
            next_seq: 0,
            iq: IssueQueue::new(),
            dispatch_queue: StageQueue::new(
                self.cycle
                    .period()
                    .0
                    .saturating_mul(self.config.rename_to_iew_delay as u64),
                self.config.dispatch_queue_entries(),
            ),
            pending_memory: BTreeMap::new(),
            pending_writebacks: BTreeMap::new(),
            fu_used: [0; 3],
            alu_busy: vec![0; self.config.alu_units.get()],
            multiply_divide_busy: vec![0; self.config.multiply_divide_units.get()],
            load_ports_used: 0,
            store_ports_used: 0,
            pending_sync: None,
            stores: Stores::default(),
            lsq: Lsq::new(
                self.config.load_queue_entries.get(),
                self.config.store_queue_entries.get(),
            ),
            store_set: saved.store_set,
            exit: None,
            roi_boundary: saved.roi_boundary,
            access: self.access.clone(),
        };
        restored.committed_history = restored.predictor.history_value();
        restored.reset_window();
        restored.fetch_generation = saved.fetch_generation;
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
        self.config.request_window()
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
                self.metrics.cycles += 1;
                self.metrics.observe(
                    self.rob.len(),
                    self.iq.len(),
                    self.lsq.len_loads(),
                    self.lsq.len_stores(),
                    self.stores.len(),
                    self.fetch_queue.len(),
                );
                let level = self.arch.interrupt_lines(at);
                let boundary = self.arch.needs_interrupt_boundary(level);
                let drain_for_interrupt = boundary
                    && (!self.rob.is_empty()
                        || !self.pending_memory.is_empty()
                        || self.pending_sync.is_some());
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
                self.writeback_step(at);
                if let Err(fault) = self.fetch_step(at, &mut actions) {
                    self.stopped = true;
                    actions.push(self.arch.stop_on_fault(fault));
                    return actions;
                }
                self.decode_step(at);
                if !drain_for_interrupt {
                    self.dispatch_step(at, &mut actions);
                }
                self.iew_dispatch_step(at);
                if let Err(fault) = self.issue_step(at, &mut actions) {
                    self.stopped = true;
                    actions.push(self.arch.stop_on_fault(fault));
                    return actions;
                }
                let waiting = match self.commit_step(at, &mut actions) {
                    Ok(waiting) => waiting,
                    Err(fault) => {
                        self.stopped = true;
                        actions.push(self.arch.stop_on_fault(fault));
                        true
                    }
                };
                if !self.stopped
                    && let Some(action) = self.drain_buffer(at)
                {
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
        actions
    }
}
#[cfg(test)]
mod tests {
    mod timing;
    use super::*;
    use crate::clock::{CpuClock, Tick};
    use crate::memory::{Fault as TargetFault, Response, ResponseResult};

    fn drive(
        words: &[u32],
        observe: impl FnMut(&mut OutOfOrderCore),
    ) -> (OutOfOrderCore, Vec<(u64, u64, Operation)>) {
        drive_with_config(words, OutOfOrderConfig::default(), observe)
    }

    fn drive_with_config(
        words: &[u32],
        config: OutOfOrderConfig,
        observe: impl FnMut(&mut OutOfOrderCore),
    ) -> (OutOfOrderCore, Vec<(u64, u64, Operation)>) {
        drive_core(
            words,
            ArchState::new(0, 256).with_trace(true),
            config,
            observe,
        )
    }

    fn drive_core(
        words: &[u32],
        arch: ArchState,
        config: OutOfOrderConfig,
        mut observe: impl FnMut(&mut OutOfOrderCore),
    ) -> (OutOfOrderCore, Vec<(u64, u64, Operation)>) {
        let mut cpu = OutOfOrderCore::configured(arch, CpuClock::new(Tick(1)).unwrap(), config);
        let mut deliveries: BTreeMap<u64, Vec<Response>> = BTreeMap::new();
        let mut requests = Vec::new();
        for at in 0..4096 {
            for response in deliveries.remove(&at).unwrap_or_default() {
                cpu.on_event(at, SourceEvent::Response(response));
            }
            let actions = cpu.on_event(at, SourceEvent::Wake);
            observe(&mut cpu);
            for action in actions {
                match action {
                    SourceAction::Send {
                        at: send_at,
                        id,
                        address,
                        operation,
                    } => {
                        let (delay, result) = match &operation {
                            Operation::Fetch { size } => {
                                let start = (address.0 / 4) as usize;
                                let count = *size / 4;
                                let fetched = (0..count)
                                    .map(|index| words.get(start + index))
                                    .collect::<Option<Vec<_>>>();
                                let result = fetched.map_or(
                                    ResponseResult::Fault(TargetFault::Unmapped),
                                    |words| {
                                        let mut bytes = Vec::with_capacity(count * 4);
                                        for word in words {
                                            bytes.extend_from_slice(&word.to_le_bytes());
                                        }
                                        ResponseResult::ReadData(bytes.into())
                                    },
                                );
                                (1, result)
                            }
                            Operation::Read { size } => {
                                let bytes = match size {
                                    1 => vec![41],
                                    2 => 41u16.to_le_bytes().to_vec(),
                                    4 => 41u32.to_le_bytes().to_vec(),
                                    8 => 41u64.to_le_bytes().to_vec(),
                                    _ => panic!("unexpected read size {size}"),
                                };
                                (7, ResponseResult::ReadData(bytes.into()))
                            }
                            Operation::Write { .. } => (7, ResponseResult::WriteAck),
                            Operation::Atomic { width, .. } => {
                                let mut bytes = 41u64.to_le_bytes().to_vec();
                                bytes.truncate(width.bytes());
                                (7, ResponseResult::ReadData(bytes.into()))
                            }
                            other => panic!("unexpected operation {other:?}"),
                        };
                        requests.push((send_at, address.0, operation));
                        deliveries.entry(at + delay).or_default().push(Response {
                            source: 0,
                            id,
                            result,
                        });
                    }
                    SourceAction::SynchronizeInstructions { id } => {
                        deliveries.entry(at + 1).or_default().push(Response {
                            source: 0,
                            id,
                            result: ResponseResult::WriteAck,
                        });
                    }
                    SourceAction::Stop(_) | SourceAction::Exit(_) => return (cpu, requests),
                    SourceAction::WakeAt(_) | SourceAction::ClearReservation => (),
                    other => panic!("unexpected action {other:?}"),
                }
            }
        }
        panic!("missing terminal fault");
    }

    #[test]
    fn independent_alu_executes_while_an_older_load_waits() {
        let mut out_of_order = false;
        let (cpu, _) = drive(&[0x00013083, 0x00500193, 0x00308233, 0], |cpu| {
            if !cpu.pending_memory.is_empty() && cpu.rob.get(&1).is_some_and(|entry| entry.ready) {
                out_of_order = true;
            }
        });
        assert!(out_of_order);
        assert_eq!(cpu.arch.registers[1], 41);
        assert_eq!(cpu.arch.registers[3], 5);
        assert_eq!(cpu.arch.registers[4], 46);
        assert_eq!(
            cpu.arch.commits.iter().map(|c| c.pc).collect::<Vec<_>>(),
            [0, 4, 8]
        );
        assert_eq!(cpu.arch.fault.as_ref().unwrap().pc, 12);
    }

    #[test]
    fn mispredicted_branch_squashes_younger_instructions_and_refetches_target() {
        let (cpu, _) = drive(&[0x00000463, 0x00900293, 0x00300313, 0], |_| {});
        assert_eq!(cpu.metrics.branch_redirects, 1);
        assert_eq!(cpu.arch.registers[5], 0);
        assert_eq!(cpu.arch.registers[6], 3);
        assert_eq!(
            cpu.arch.commits.iter().map(|c| c.pc).collect::<Vec<_>>(),
            [0, 8]
        );
        assert_eq!(cpu.arch.fault.as_ref().unwrap().pc, 12);
    }

    #[test]
    fn equal_target_branches_repair_history_before_younger_predictions() {
        for (word, taken) in [(0x00001263, false), (0x00000263, true)] {
            let config = OutOfOrderConfig {
                direction_entries: 8,
                history_bits: 2,
                ..OutOfOrderConfig::default()
            };
            let mut saved = false;
            let mut younger = None;
            let (cpu, _) = drive_with_config(&[word, 0x00001263, 0], config, |cpu| {
                if cpu.last_event == Some(0) {
                    let predicted = cpu.fetch_pending.front().unwrap().prediction;
                    assert!(!predicted.taken);
                    assert_eq!(predicted.next, 4);
                    cpu.pause_fetch(true);
                }
                if !saved && cpu.metrics.committed == 1 {
                    assert_eq!(cpu.arch.pc, 4);
                    assert_eq!(cpu.committed_history, u64::from(taken));
                    assert_eq!(cpu.predictor.history_value(), cpu.committed_history);
                    cpu.save_cpu().unwrap();
                    saved = true;
                    cpu.pause_fetch(false);
                }
                if let Some(entry) = cpu.rob.values().find(|e| e.pc == 4) {
                    younger = Some(entry.fetch_history);
                }
            });
            assert!(saved);
            assert_eq!(younger, Some(u64::from(taken)));
            assert_eq!(cpu.committed_history, u64::from(taken) << 1);
            assert_eq!(cpu.predictor.history_value(), cpu.committed_history);
        }
    }

    #[test]
    fn external_interrupt_makes_progress_in_a_busy_window() {
        for (enabled, withdraw) in [(false, false), (true, true), (true, false)] {
            let line = std::rc::Rc::new(std::cell::Cell::new(false));
            let mut arch = ArchState::new(0, 256).with_trace(true).with_budget(96);
            arch.machine = Some(crate::machine::Machine::default());
            arch.machine_external = Some(line.clone());
            let enable = if enabled { 0x30046073 } else { 0x13 };
            let words = [
                0x02000093, 0x30509073, 0x80000093, 0x30409073, enable, 0x0000006f, 0x13, 0x13,
                0x00118193, 0x30200073,
            ];
            let config = OutOfOrderConfig {
                btb_entries: 16,
                alu_latency: NonZeroUsize::new(4).unwrap(),
                ..OutOfOrderConfig::default()
            };
            let mut raised = None;
            let mut vector = None;
            let mut busy = 0;
            let (cpu, _) = drive_core(&words, arch, config, |cpu| {
                let at = cpu.last_event.unwrap();
                let state = cpu.arch.machine.as_ref().unwrap().snapshot();
                if raised.is_none() && cpu.arch.committed >= 24 {
                    assert!(cpu.predictor.lookup(20).hit);
                    assert!(cpu.rob.len() >= 3);
                    assert_ne!(state.mie & 2048, 0);
                    assert_eq!(state.mstatus & 8 != 0, enabled);
                    raised = Some(at);
                    line.set(true);
                } else if let Some(start) = raised {
                    if withdraw && at == start + 1 {
                        line.set(false);
                    }
                    if line.get() && !cpu.rob.is_empty() {
                        busy += 1;
                    }
                    if cpu.arch.pc == 32 && vector.is_none() {
                        assert_eq!(state.mcause, (1 << 63) | 11);
                        assert_eq!(state.mepc, 20);
                        vector = Some(at);
                        line.set(false);
                    }
                }
            });
            assert!(busy > 0 || withdraw);
            let expected = enabled && !withdraw;
            assert_eq!(cpu.arch.registers[3], u64::from(expected));
            assert_eq!(vector.is_some(), expected);
            if let Some(at) = vector {
                assert!(at - raised.unwrap() <= config.rob_entries.get() as u64 + 4);
                assert!(
                    cpu.arch
                        .commits
                        .windows(3)
                        .any(|c| c[0].pc == 32 && c[1].pc == 36 && c[2].pc == 20)
                );
            }
            assert!(cpu.last_event.unwrap() < 96 * 5);
        }
    }

    #[test]
    fn branch_history_survives_mispredict_rollback() {
        let config = OutOfOrderConfig {
            direction_entries: 16,
            history_bits: 4,
            ..OutOfOrderConfig::default()
        };
        let (cpu, _) = drive_with_config(&[0x00000463, 0x00900293, 0x00300313, 0], config, |_| {});
        assert_eq!(cpu.predictor.history_value(), 1);
        assert_eq!(cpu.committed_history, 1);
    }

    #[test]
    fn dependent_branch_resolution_squashes_already_dispatched_younger_instructions() {
        let (cpu, _) = drive(&[0x00013083, 0x00009463, 0x00900293, 0x00300293, 0], |_| {});
        assert_eq!(cpu.arch.registers[5], 3);
        assert_eq!(
            cpu.arch.commits.iter().map(|c| c.pc).collect::<Vec<_>>(),
            [0, 4, 12]
        );
        assert_eq!(cpu.arch.fault.as_ref().unwrap().pc, 16);
    }

    #[test]
    fn squashing_serializing_younger_instruction_resumes_fetch() {
        let (cpu, _) = drive(&[0x00013083, 0x00009463, 0x0000100f, 0x00300293, 0], |_| {});
        assert!(!cpu.serial_pending);
        assert_eq!(
            cpu.arch.commits.iter().map(|c| c.pc).collect::<Vec<_>>(),
            [0, 4, 12]
        );
        assert_eq!(cpu.timing.instruction_syncs, 0);
        assert_eq!(cpu.arch.fault.as_ref().unwrap().pc, 16);
    }

    #[test]
    fn store_releases_only_after_write_acknowledgement() {
        let (cpu, requests) = drive(&[0x00700293, 0x00512023, 0], |_| {});
        assert!(requests.iter().any(|(_, address, operation)| {
            *address == 256
                && matches!(operation, Operation::Write { data } if data == &[7, 0, 0, 0])
        }));
        assert_eq!(
            cpu.arch.commits.iter().map(|c| c.pc).collect::<Vec<_>>(),
            [0, 4]
        );
        assert_eq!(cpu.arch.fault.as_ref().unwrap().pc, 8);
    }

    #[test]
    fn fence_i_invalidates_branch_targets_before_refetch() {
        let config = OutOfOrderConfig {
            btb_entries: 8,
            ..OutOfOrderConfig::default()
        };
        let mut trained = false;
        let (cpu, _) = drive_with_config(&[0x0080006f, 0, 0x0000100f, 0], config, |cpu| {
            if cpu.pending_sync.is_some() {
                let prediction = cpu.predictor.lookup(0);
                trained = prediction.hit && prediction.next == 8;
            }
        });
        assert!(trained);
        assert_eq!(cpu.timing.instruction_sync_completed, 1);
        assert!(!cpu.predictor.lookup(0).hit);
    }

    #[test]
    fn fence_i_waits_for_instruction_sync_before_retiring() {
        let (cpu, _) = drive(&[0x0000100f, 0x00700293, 0], |_| {});
        assert_eq!(
            cpu.arch.commits.iter().map(|c| c.pc).collect::<Vec<_>>(),
            [0, 4]
        );
        assert_eq!(cpu.timing.instruction_syncs, 1);
        assert_eq!(cpu.timing.instruction_sync_completed, 1);
        assert_eq!(cpu.arch.registers[5], 7);
        assert_eq!(cpu.arch.fault.as_ref().unwrap().pc, 8);
    }

    #[test]
    fn fetch_and_dispatch_width_issue_multiple_instructions_per_cycle() {
        let config = OutOfOrderConfig {
            fetch_width: NonZeroUsize::new(2).unwrap(),
            fetch_depth: NonZeroUsize::new(8).unwrap(),
            dispatch_width: NonZeroUsize::new(2).unwrap(),
            ..OutOfOrderConfig::default()
        };
        let (cpu, requests) =
            drive_with_config(&[0x00108093, 0x00108093, 0x00108093, 0], config, |_| {});
        assert!(requests.iter().any(|(_, _, operation)| {
            matches!(operation, Operation::Fetch { size } if *size > 4)
        }));
        assert_eq!(cpu.arch.registers[1], 3);
        assert_eq!(
            cpu.arch.commits.iter().map(|c| c.pc).collect::<Vec<_>>(),
            [0, 4, 8]
        );
        assert_eq!(cpu.arch.fault.as_ref().unwrap().pc, 12);
    }

    #[test]
    fn writeback_width_limits_ready_results() {
        let config = OutOfOrderConfig {
            fetch_width: NonZeroUsize::new(4).unwrap(),
            fetch_depth: NonZeroUsize::new(16).unwrap(),
            decode_width: NonZeroUsize::new(4).unwrap(),
            rename_width: NonZeroUsize::new(4).unwrap(),
            dispatch_width: NonZeroUsize::new(4).unwrap(),
            issue_width: NonZeroUsize::new(4).unwrap(),
            commit_width: NonZeroUsize::new(4).unwrap(),
            wb_width: NonZeroUsize::new(1).unwrap(),
            alu_units: NonZeroUsize::new(4).unwrap(),
            alu_latency: NonZeroUsize::new(2).unwrap(),
            ..OutOfOrderConfig::default()
        };
        let (cpu, _) = drive_with_config(
            &[0x00100093, 0x00200113, 0x00300193, 0x00400213, 0],
            config,
            |_| {},
        );
        assert_eq!(cpu.arch.registers[1], 1);
        assert_eq!(cpu.arch.registers[2], 2);
        assert_eq!(cpu.arch.registers[3], 3);
        assert_eq!(cpu.arch.registers[4], 4);
        assert!(cpu.metrics.writeback_stalled_cycles > 0);
        assert_eq!(
            cpu.arch.commits.iter().map(|c| c.pc).collect::<Vec<_>>(),
            [0, 4, 8, 12]
        );
        assert_eq!(cpu.arch.fault.as_ref().unwrap().pc, 16);
    }

    #[test]
    fn cache_load_ports_limit_concurrent_loads() {
        let config = OutOfOrderConfig {
            fetch_width: NonZeroUsize::new(4).unwrap(),
            fetch_depth: NonZeroUsize::new(16).unwrap(),
            decode_width: NonZeroUsize::new(4).unwrap(),
            rename_width: NonZeroUsize::new(4).unwrap(),
            dispatch_width: NonZeroUsize::new(4).unwrap(),
            issue_width: NonZeroUsize::new(4).unwrap(),
            commit_width: NonZeroUsize::new(4).unwrap(),
            memory_units: NonZeroUsize::new(4).unwrap(),
            cache_load_ports: NonZeroUsize::new(1).unwrap(),
            ..OutOfOrderConfig::default()
        };
        let (cpu, _) = drive_with_config(&[0x00013083, 0x00813183, 0x00308233, 0], config, |_| {});
        assert!(cpu.metrics.fu_wait_events > 0);
        assert_eq!(cpu.arch.registers[1], 41);
        assert_eq!(cpu.arch.registers[3], 41);
        assert_eq!(cpu.arch.registers[4], 82);
        assert_eq!(
            cpu.arch.commits.iter().map(|c| c.pc).collect::<Vec<_>>(),
            [0, 4, 8]
        );
        assert_eq!(cpu.arch.fault.as_ref().unwrap().pc, 12);
    }

    #[test]
    fn cache_store_ports_limit_concurrent_stores() {
        let config = OutOfOrderConfig {
            fetch_width: NonZeroUsize::new(4).unwrap(),
            fetch_depth: NonZeroUsize::new(16).unwrap(),
            decode_width: NonZeroUsize::new(4).unwrap(),
            rename_width: NonZeroUsize::new(4).unwrap(),
            dispatch_width: NonZeroUsize::new(4).unwrap(),
            issue_width: NonZeroUsize::new(4).unwrap(),
            commit_width: NonZeroUsize::new(4).unwrap(),
            memory_units: NonZeroUsize::new(4).unwrap(),
            cache_store_ports: NonZeroUsize::new(1).unwrap(),
            ..OutOfOrderConfig::default()
        };
        let (cpu, requests) = drive_with_config(
            &[0x00700293, 0x00900313, 0x00512023, 0x00612423, 0],
            config,
            |_| {},
        );
        assert!(cpu.metrics.fu_wait_events > 0);
        assert!(requests.iter().any(|(_, address, operation)| {
            *address == 256
                && matches!(operation, Operation::Write { data } if data == &[7, 0, 0, 0])
        }));
        assert_eq!(cpu.arch.registers[5], 7);
        assert_eq!(cpu.arch.registers[6], 9);
        assert_eq!(
            cpu.arch.commits.iter().map(|c| c.pc).collect::<Vec<_>>(),
            [0, 4, 8, 12]
        );
        assert_eq!(cpu.arch.fault.as_ref().unwrap().pc, 16);
    }

    #[test]
    fn nonpipelined_alu_serializes_issue() {
        let config = OutOfOrderConfig {
            fetch_width: NonZeroUsize::new(4).unwrap(),
            fetch_depth: NonZeroUsize::new(16).unwrap(),
            decode_width: NonZeroUsize::new(4).unwrap(),
            rename_width: NonZeroUsize::new(4).unwrap(),
            dispatch_width: NonZeroUsize::new(4).unwrap(),
            issue_width: NonZeroUsize::new(4).unwrap(),
            commit_width: NonZeroUsize::new(4).unwrap(),
            alu_units: NonZeroUsize::new(1).unwrap(),
            alu_latency: NonZeroUsize::new(2).unwrap(),
            alu_pipelined: false,
            ..OutOfOrderConfig::default()
        };
        let (cpu, _) = drive_with_config(&[0x00100093, 0x00200113, 0x00300193, 0], config, |_| {});
        assert!(cpu.metrics.fu_wait_events > 0);
        assert_eq!(cpu.arch.registers[1], 1);
        assert_eq!(cpu.arch.registers[2], 2);
        assert_eq!(cpu.arch.registers[3], 3);
        assert_eq!(
            cpu.arch.commits.iter().map(|c| c.pc).collect::<Vec<_>>(),
            [0, 4, 8]
        );
        assert_eq!(cpu.arch.fault.as_ref().unwrap().pc, 12);
    }

    #[test]
    fn multiply_and_divide_latencies_preserve_results() {
        let config = OutOfOrderConfig {
            fetch_width: NonZeroUsize::new(4).unwrap(),
            fetch_depth: NonZeroUsize::new(16).unwrap(),
            decode_width: NonZeroUsize::new(4).unwrap(),
            rename_width: NonZeroUsize::new(4).unwrap(),
            dispatch_width: NonZeroUsize::new(4).unwrap(),
            issue_width: NonZeroUsize::new(4).unwrap(),
            commit_width: NonZeroUsize::new(4).unwrap(),
            multiply_divide_units: NonZeroUsize::new(1).unwrap(),
            multiply_latency: NonZeroUsize::new(3).unwrap(),
            divide_latency: NonZeroUsize::new(20).unwrap(),
            ..OutOfOrderConfig::default()
        };
        let (cpu, _) = drive_with_config(
            &[
                0x02a00093, 0x00600113, 0x022081b3, 0x0220c233, 0x004182b3, 0, 0, 0, 0, 0, 0,
            ],
            config,
            |_| {},
        );
        assert_eq!(cpu.arch.registers[3], 252);
        assert_eq!(cpu.arch.registers[4], 7);
        assert_eq!(cpu.arch.registers[5], 259);
        assert_eq!(
            cpu.arch.commits.iter().map(|c| c.pc).collect::<Vec<_>>(),
            [0, 4, 8, 12, 16]
        );
        assert_eq!(cpu.arch.fault.as_ref().unwrap().pc, 20);
    }

    #[test]
    fn configuration_rejects_invalid_resource_sizes() {
        let mut config = OutOfOrderConfig::default();
        assert!(config.validate().is_ok());
        config.physical_registers = NonZeroUsize::new(32).unwrap();
        assert!(config.validate().is_err());
        let mut config = OutOfOrderConfig {
            history_bits: 4,
            ..Default::default()
        };
        assert!(config.validate().is_err());
        config.direction_entries = 16;
        assert!(config.validate().is_ok());
        let mut config = OutOfOrderConfig {
            lfst_entries: NonZeroUsize::new(3).unwrap(),
            ..Default::default()
        };
        assert!(config.validate().is_err());
        config.lfst_entries = NonZeroUsize::new(1024).unwrap();
        config.ssit_assoc = NonZeroUsize::new(3).unwrap();
        assert!(config.validate().is_err());
        let mut zero_load_queue = serde_json::to_value(OutOfOrderConfig::default()).unwrap();
        zero_load_queue["load_queue_entries"] = serde_json::json!(0);
        assert!(serde_json::from_value::<OutOfOrderConfig>(zero_load_queue).is_err());
        let mut zero_store_queue = serde_json::to_value(OutOfOrderConfig::default()).unwrap();
        zero_store_queue["store_queue_entries"] = serde_json::json!(0);
        assert!(serde_json::from_value::<OutOfOrderConfig>(zero_store_queue).is_err());
        let small_fetch_buffer = OutOfOrderConfig {
            fetch_buffer_bytes: NonZeroUsize::new(3).unwrap(),
            ..OutOfOrderConfig::default()
        };
        assert!(small_fetch_buffer.validate().is_err());
    }

    #[test]
    fn multiple_loads_issue_before_earlier_responses_return() {
        let mut overlapped = false;
        let (cpu, _) = drive(&[0x00013083, 0x00813183, 0x00308233, 0], |cpu| {
            if cpu.pending_memory.len() >= 2 {
                overlapped = true;
            }
        });
        assert!(overlapped);
        assert!(cpu.metrics.cycles > 0);
        assert!(cpu.metrics.loads_sent >= 2);
        assert_eq!(
            cpu.metrics.rob_occupancy.iter().sum::<u64>(),
            cpu.metrics.cycles
        );
        assert_eq!(cpu.arch.registers[1], 41);
        assert_eq!(cpu.arch.registers[3], 41);
        assert_eq!(cpu.arch.registers[4], 82);
        assert_eq!(
            cpu.arch.commits.iter().map(|c| c.pc).collect::<Vec<_>>(),
            [0, 4, 8]
        );
        assert_eq!(cpu.arch.fault.as_ref().unwrap().pc, 12);
    }

    #[test]
    fn younger_load_forwards_from_retired_store_buffer() {
        let (cpu, requests) = drive(&[0x00700293, 0x00512023, 0x00012303, 0], |_| {});
        assert!(
            requests
                .iter()
                .any(|(_, address, operation)| *address == 256
                    && matches!(operation, Operation::Write { data } if data == &[7, 0, 0, 0]))
        );
        assert!(
            !requests
                .iter()
                .any(|(_, _, operation)| matches!(operation, Operation::Read { .. }))
        );
        assert_eq!(cpu.metrics.load_forwarded, 1);
        assert_eq!(cpu.metrics.stores_committed, 1);
        assert!(cpu.metrics.store_writes_sent >= 1);
        assert_eq!(cpu.arch.registers[6], 7);
        assert_eq!(
            cpu.arch.commits.iter().map(|c| c.pc).collect::<Vec<_>>(),
            [0, 4, 8]
        );
        assert_eq!(cpu.arch.fault.as_ref().unwrap().pc, 12);
    }

    #[test]
    fn younger_load_bypasses_nonoverlapping_uncommitted_store() {
        let mut bypassed = false;
        let (cpu, _) = drive(
            &[0x00002283, 0x00700313, 0x10602023, 0x20002383, 0],
            |cpu| {
                if cpu.lsq.store_has_data(2)
                    && cpu.pending_memory.values().any(|memory| memory.seq == 3)
                {
                    bypassed = true;
                }
            },
        );
        assert!(bypassed);
        assert_eq!(cpu.arch.registers[7], 41);
        assert_eq!(
            cpu.arch.commits.iter().map(|c| c.pc).collect::<Vec<_>>(),
            [0, 4, 8, 12]
        );
        assert_eq!(cpu.arch.fault.as_ref().unwrap().pc, 16);
    }

    #[test]
    fn younger_load_forwards_from_uncommitted_store() {
        let mut forwarded_early = false;
        let (cpu, requests) = drive(
            &[0x00002283, 0x00700313, 0x10602023, 0x10002383, 0],
            |cpu| {
                if cpu.lsq.store_has_data(2) && cpu.rob.get(&3).is_some_and(|entry| entry.ready) {
                    forwarded_early = true;
                }
            },
        );
        assert!(forwarded_early);
        assert!(
            !requests
                .iter()
                .any(|(_, address, operation)| *address == 256
                    && matches!(operation, Operation::Read { .. }))
        );
        assert_eq!(cpu.metrics.load_forwarded, 1);
        assert_eq!(cpu.arch.registers[7], 7);
        assert_eq!(
            cpu.arch.commits.iter().map(|c| c.pc).collect::<Vec<_>>(),
            [0, 4, 8, 12]
        );
        assert_eq!(cpu.arch.fault.as_ref().unwrap().pc, 16);
    }

    #[test]
    fn younger_load_reading_past_unknown_store_replays_after_store_resolves() {
        let mut speculated = false;
        let (cpu, _) = drive(
            &[
                0x00002283, 0x0d728293, 0x00700313, 0x0062a023, 0x10002383, 0,
            ],
            |cpu| {
                if !cpu.lsq.store_has_data(3) && cpu.lsq.load_access(4).is_some() {
                    speculated = true;
                }
            },
        );
        assert!(speculated);
        assert_eq!(cpu.metrics.memory_order_violations, 1);
        assert_eq!(cpu.arch.registers[7], 7);
        assert_eq!(
            cpu.arch.commits.iter().map(|c| c.pc).collect::<Vec<_>>(),
            [0, 4, 8, 12, 16]
        );
        assert_eq!(cpu.arch.fault.as_ref().unwrap().pc, 20);
    }

    #[test]
    fn store_set_prediction_avoids_repeated_load_violation() {
        let (cpu, _) = drive(
            &[
                0x00200493, 0x00700313, 0x00002283, 0x0d728293, 0x0062a023, 0x10002383, 0xfff48493,
                0xfe0496e3, 0,
            ],
            |_| {},
        );
        assert_eq!(cpu.arch.registers[7], 7);
        assert_eq!(cpu.arch.registers[9], 0);
        assert_eq!(cpu.metrics.memory_order_violations, 1);
        assert!(cpu.metrics.store_set_predictions > 0);
        assert!(cpu.metrics.store_set_wait_events > 0);
        assert_eq!(cpu.arch.fault.as_ref().unwrap().pc, 32);
    }

    #[test]
    fn completed_speculative_load_replays_after_older_store_resolves() {
        let mut speculated = false;
        let (cpu, _) = drive(
            &[
                0x00002283, 0x0d728293, 0x0002a283, 0x00700313, 0x0d728293, 0x0062a023, 0x10002383,
                0,
            ],
            |cpu| {
                if !cpu.lsq.store_has_data(5) && cpu.lsq.load_access(6).is_some() {
                    speculated = true;
                }
            },
        );
        assert!(speculated);
        assert_eq!(cpu.metrics.memory_order_violations, 1);
        assert_eq!(cpu.arch.registers[7], 7);
        assert_eq!(
            cpu.arch.commits.iter().map(|c| c.pc).collect::<Vec<_>>(),
            [0, 4, 8, 12, 16, 20, 24]
        );
        assert_eq!(cpu.arch.fault.as_ref().unwrap().pc, 28);
    }

    #[test]
    fn squashed_speculative_load_response_is_ignored() {
        let (cpu, requests) = drive(&[0x00013083, 0x00009463, 0x00012283, 0x00300313, 0], |_| {});
        assert!(requests.iter().any(|(_, address, operation)| {
            *address == 256 && matches!(operation, Operation::Read { .. })
        }));
        assert_eq!(cpu.arch.registers[5], 0);
        assert_eq!(cpu.arch.registers[6], 3);
        assert_eq!(
            cpu.arch.commits.iter().map(|c| c.pc).collect::<Vec<_>>(),
            [0, 4, 12]
        );
        assert_eq!(cpu.arch.fault.as_ref().unwrap().pc, 16);
    }

    #[test]
    fn load_queue_capacity_stalls_dispatch_until_commit() {
        let config = OutOfOrderConfig {
            fetch_width: NonZeroUsize::new(4).unwrap(),
            fetch_depth: NonZeroUsize::new(16).unwrap(),
            decode_width: NonZeroUsize::new(4).unwrap(),
            rename_width: NonZeroUsize::new(4).unwrap(),
            dispatch_width: NonZeroUsize::new(4).unwrap(),
            issue_width: NonZeroUsize::new(4).unwrap(),
            commit_width: NonZeroUsize::new(4).unwrap(),
            load_queue_entries: NonZeroUsize::new(1).unwrap(),
            ..OutOfOrderConfig::default()
        };
        let (cpu, _) = drive_with_config(&[0x00013083, 0x00813183, 0, 0], config, |_| {});
        assert!(cpu.metrics.load_queue_full_cycles > 0);
        assert_eq!(
            cpu.metrics.load_queue_occupancy.iter().sum::<u64>(),
            cpu.metrics.cycles
        );
        assert_eq!(cpu.arch.registers[1], 41);
        assert_eq!(cpu.arch.registers[3], 41);
        assert_eq!(
            cpu.arch.commits.iter().map(|c| c.pc).collect::<Vec<_>>(),
            [0, 4]
        );
        assert_eq!(cpu.arch.fault.as_ref().unwrap().pc, 8);
        assert!(cpu.lsq.is_empty());
    }

    #[test]
    fn store_queue_capacity_releases_slot_at_commit_before_write_ack() {
        let config = OutOfOrderConfig {
            fetch_width: NonZeroUsize::new(4).unwrap(),
            fetch_depth: NonZeroUsize::new(16).unwrap(),
            decode_width: NonZeroUsize::new(4).unwrap(),
            rename_width: NonZeroUsize::new(4).unwrap(),
            dispatch_width: NonZeroUsize::new(4).unwrap(),
            issue_width: NonZeroUsize::new(4).unwrap(),
            commit_width: NonZeroUsize::new(4).unwrap(),
            store_queue_entries: NonZeroUsize::new(1).unwrap(),
            ..OutOfOrderConfig::default()
        };
        let mut reused_before_ack = false;
        let (cpu, requests) = drive_with_config(
            &[0x00700293, 0x00900313, 0x00512023, 0x00612423, 0],
            config,
            |cpu| {
                if cpu.metrics.stores_committed == 2 && cpu.metrics.store_writes_completed == 0 {
                    reused_before_ack = true;
                }
            },
        );
        assert!(reused_before_ack);
        assert!(cpu.metrics.store_queue_full_cycles > 0);
        assert_eq!(
            cpu.metrics.store_queue_occupancy.iter().sum::<u64>(),
            cpu.metrics.cycles
        );
        assert_eq!(cpu.metrics.stores_committed, 2);
        assert!(requests.iter().any(|(_, address, operation)| {
            *address == 256
                && matches!(operation, Operation::Write { data } if data == &[7, 0, 0, 0])
        }));
        assert_eq!(cpu.stores.byte(264, None), Some(9));
        assert_eq!(
            cpu.arch.commits.iter().map(|c| c.pc).collect::<Vec<_>>(),
            [0, 4, 8, 12]
        );
        assert_eq!(cpu.arch.fault.as_ref().unwrap().pc, 16);
        assert!(cpu.lsq.is_empty());
    }

    #[test]
    fn squashed_speculative_load_releases_load_queue_slot() {
        let config = OutOfOrderConfig {
            load_queue_entries: NonZeroUsize::new(2).unwrap(),
            ..OutOfOrderConfig::default()
        };
        let (cpu, _) = drive_with_config(
            &[0x00013083, 0x00009463, 0x00012283, 0x00012303, 0],
            config,
            |_| {},
        );
        assert!(cpu.metrics.load_queue_full_cycles > 0);
        assert_eq!(cpu.arch.registers[5], 0);
        assert_eq!(cpu.arch.registers[6], 41);
        assert_eq!(
            cpu.arch.commits.iter().map(|c| c.pc).collect::<Vec<_>>(),
            [0, 4, 12]
        );
        assert_eq!(cpu.arch.fault.as_ref().unwrap().pc, 16);
        assert!(cpu.lsq.is_empty());
    }

    #[test]
    fn squashed_speculative_store_releases_store_queue_slot() {
        let config = OutOfOrderConfig {
            store_queue_entries: NonZeroUsize::new(1).unwrap(),
            ..OutOfOrderConfig::default()
        };
        let (cpu, requests) = drive_with_config(
            &[0x00013083, 0x00009463, 0x00012023, 0x00112223, 0],
            config,
            |_| {},
        );
        assert!(requests.iter().any(|(_, address, operation)| {
            *address == 260
                && matches!(operation, Operation::Write { data } if data == &[41, 0, 0, 0])
        }));
        assert!(!requests.iter().any(|(_, address, operation)| {
            *address == 256 && matches!(operation, Operation::Write { .. })
        }));
        assert_eq!(
            cpu.arch.commits.iter().map(|c| c.pc).collect::<Vec<_>>(),
            [0, 4, 12]
        );
        assert_eq!(cpu.arch.fault.as_ref().unwrap().pc, 16);
        assert!(cpu.lsq.is_empty());
    }

    #[test]
    fn forward_stage_delays_add_latency_without_changing_results() {
        let words = [0x00100093, 0x00108093, 0x00108093, 0];
        let (baseline, _) = drive(&words, |_| {});
        for config in [
            OutOfOrderConfig {
                fetch_to_decode_delay: 1,
                ..OutOfOrderConfig::default()
            },
            OutOfOrderConfig {
                decode_to_rename_delay: 1,
                ..OutOfOrderConfig::default()
            },
            OutOfOrderConfig {
                rename_to_iew_delay: 1,
                ..OutOfOrderConfig::default()
            },
            OutOfOrderConfig {
                iew_to_commit_delay: 1,
                ..OutOfOrderConfig::default()
            },
        ] {
            let (cpu, _) = drive_with_config(&words, config, |_| {});
            assert!(cpu.metrics.cycles > baseline.metrics.cycles);
            assert_eq!(cpu.arch.registers[1], 3);
            assert_eq!(
                cpu.arch.commits.iter().map(|c| c.pc).collect::<Vec<_>>(),
                [0, 4, 8]
            );
            assert_eq!(cpu.arch.fault.as_ref().unwrap().pc, 12);
        }
    }

    #[test]
    fn backward_stage_delays_add_redirect_latency() {
        let branch = [0x00000463, 0x00900293, 0x00300313, 0];
        let (baseline, _) = drive(&branch, |_| {});
        let config = OutOfOrderConfig {
            iew_to_fetch_delay: 2,
            ..OutOfOrderConfig::default()
        };
        let (cpu, _) = drive_with_config(&branch, config, |_| {});
        assert!(cpu.metrics.cycles > baseline.metrics.cycles);
        assert_eq!(cpu.arch.registers[5], 0);
        assert_eq!(cpu.arch.registers[6], 3);
        assert_eq!(
            cpu.arch.commits.iter().map(|c| c.pc).collect::<Vec<_>>(),
            [0, 8]
        );
        assert_eq!(cpu.arch.fault.as_ref().unwrap().pc, 12);
        let fence = [0x0000100f, 0x00700293, 0];
        let (baseline, _) = drive(&fence, |_| {});
        let config = OutOfOrderConfig {
            commit_to_fetch_delay: 2,
            ..OutOfOrderConfig::default()
        };
        let (cpu, _) = drive_with_config(&fence, config, |_| {});
        assert!(cpu.metrics.cycles > baseline.metrics.cycles);
        assert_eq!(cpu.arch.registers[5], 7);
        assert_eq!(
            cpu.arch.commits.iter().map(|c| c.pc).collect::<Vec<_>>(),
            [0, 4]
        );
        assert_eq!(cpu.arch.fault.as_ref().unwrap().pc, 8);
    }

    #[test]
    fn squashing_delayed_issue_entries_releases_source_registers() {
        let config = OutOfOrderConfig {
            rename_to_iew_delay: 2,
            physical_registers: NonZeroUsize::new(40).unwrap(),
            ..OutOfOrderConfig::default()
        };
        let (cpu, _) = drive_with_config(
            &[
                0x00100093, 0x00108093, 0x00000463, 0x00108093, 0x00300093, 0x00108093, 0,
            ],
            config,
            |_| {},
        );
        assert_eq!(cpu.arch.registers[1], 4);
        assert_eq!(
            cpu.arch.commits.iter().map(|c| c.pc).collect::<Vec<_>>(),
            [0, 4, 8, 16, 20]
        );
        assert_eq!(cpu.arch.fault.as_ref().unwrap().pc, 24);
        assert_eq!(cpu.free_list.len(), 8);
    }

    #[test]
    fn memory_dispatch_separates_iq_and_lsq_capacity() {
        let config = OutOfOrderConfig {
            fetch_width: NonZeroUsize::new(2).unwrap(),
            fetch_depth: NonZeroUsize::new(16).unwrap(),
            decode_width: NonZeroUsize::new(2).unwrap(),
            rename_width: NonZeroUsize::new(2).unwrap(),
            dispatch_width: NonZeroUsize::new(2).unwrap(),
            issue_width: NonZeroUsize::new(2).unwrap(),
            commit_width: NonZeroUsize::new(2).unwrap(),
            issue_queue_entries: NonZeroUsize::new(1).unwrap(),
            load_queue_entries: NonZeroUsize::new(1).unwrap(),
            ..OutOfOrderConfig::default()
        };
        let (cpu, _) = drive_with_config(&[0x00013083, 0x00500193, 0x0000100f, 0], config, |_| {});
        assert_eq!(cpu.metrics.issue_queue_full_cycles, 0);
        assert_eq!(cpu.arch.registers[1], 41);
        assert_eq!(cpu.arch.registers[3], 5);
        assert_eq!(
            cpu.arch.commits.iter().map(|c| c.pc).collect::<Vec<_>>(),
            [0, 4, 8]
        );
        assert_eq!(cpu.arch.fault.as_ref().unwrap().pc, 12);
    }

    #[test]
    fn delayed_dispatch_reserves_load_queue_slots() {
        let config = OutOfOrderConfig {
            fetch_width: NonZeroUsize::new(2).unwrap(),
            fetch_depth: NonZeroUsize::new(8).unwrap(),
            decode_width: NonZeroUsize::new(2).unwrap(),
            rename_to_iew_delay: 2,
            load_queue_entries: NonZeroUsize::new(1).unwrap(),
            ..OutOfOrderConfig::default()
        };
        let (cpu, _) = drive_with_config(&[0x00013083, 0x00813183, 0], config, |_| {});
        assert!(cpu.metrics.load_queue_full_cycles > 0);
        assert_eq!(cpu.arch.registers[1], 41);
        assert_eq!(cpu.arch.registers[3], 41);
        assert_eq!(
            cpu.arch.commits.iter().map(|c| c.pc).collect::<Vec<_>>(),
            [0, 4]
        );
        assert_eq!(cpu.arch.fault.as_ref().unwrap().pc, 8);
        assert!(cpu.lsq.is_empty());
    }

    #[test]
    fn ordered_atomic_issues_through_lsq_at_rob_head() {
        let (cpu, requests) = drive(&[0x0001232f, 0], |_| {});
        assert!(
            requests
                .iter()
                .any(|(_, _, operation)| matches!(operation, Operation::Atomic { .. }))
        );
        assert_eq!(cpu.arch.registers[6], 41);
        assert_eq!(
            cpu.arch.commits.iter().map(|c| c.pc).collect::<Vec<_>>(),
            [0]
        );
        assert_eq!(cpu.arch.fault.as_ref().unwrap().pc, 4);
        assert!(cpu.lsq.is_empty());
    }

    #[test]
    fn fetch_stage_predictor_history_advances_before_dispatch() {
        let config = OutOfOrderConfig {
            btb_entries: 16,
            direction_entries: 16,
            history_bits: 4,
            fetch_to_decode_delay: 3,
            ..OutOfOrderConfig::default()
        };
        let mut observed = false;
        let (cpu, _) = drive_with_config(&[0x01400493, 0xfff48493, 0xfe049ee3, 0], config, |cpu| {
            let fetched = cpu
                .fetch_queue
                .items()
                .find(|entry| entry.pc == 8 && entry.prediction.taken);
            if let Some(fetched) = fetched {
                assert!(fetched.branch_history.is_some());
                assert_eq!(cpu.predictor.history_value() & 1, 1);
                observed = true;
            }
        });
        assert!(observed);
        assert_eq!(cpu.arch.registers[9], 0);
        assert_eq!(cpu.arch.fault.as_ref().unwrap().pc, 12);
    }

    #[test]
    fn fetch_block_respects_alignment_width_and_capacity() {
        for pc in (0u64..64).step_by(4) {
            for width in 1..=8 {
                for free in 1..=8 {
                    for cap in 4..=32 {
                        let expected = [32, 16, 8, 4]
                            .into_iter()
                            .find(|&n| {
                                pc.is_multiple_of(n as u64)
                                    && n <= cap
                                    && n <= width * 4
                                    && n <= free * 4
                            })
                            .unwrap();
                        assert_eq!(
                            OutOfOrderCore::fetch_block_size(pc, width.min(free), cap),
                            expected,
                            "pc={pc} width={width} free={free} cap={cap}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn fetch_respects_available_slots() {
        check_fetch_window(3, 16, 8);
        check_fetch_window(4, 16, 16);
    }

    #[test]
    fn fetch_respects_buffer_capacity() {
        check_fetch_window(4, 12, 8);
        check_fetch_window(4, 8, 8);
    }

    fn check_fetch_window(depth: usize, capacity: usize, expected: usize) {
        let config = OutOfOrderConfig {
            fetch_width: NonZeroUsize::new(4).unwrap(),
            fetch_depth: NonZeroUsize::new(depth).unwrap(),
            fetch_buffer_bytes: NonZeroUsize::new(capacity).unwrap(),
            fetch_to_decode_delay: 3,
            ..OutOfOrderConfig::default()
        };
        let mut words = [0x00108093; 12];
        words[7] = 0;
        let (cpu, requests) = drive_with_config(&words, config, |_| {});
        assert!(
            matches!(requests[0], (0, 0, Operation::Fetch { size }) if size == expected),
            "{requests:?}"
        );
        assert!(
            requests
                .iter()
                .all(|(_, _, op)| matches!(op, Operation::Fetch { size } if *size <= expected))
        );
        assert!(cpu.metrics.fetch_queue_full_cycles > 0);
        assert_eq!(cpu.arch.registers[1], 7);
        assert_eq!(
            cpu.arch.commits.iter().map(|c| c.pc).collect::<Vec<_>>(),
            [0, 4, 8, 12, 16, 20, 24]
        );
        assert_eq!(cpu.arch.fault.as_ref().unwrap().pc, 28);
    }

    #[test]
    fn fetch_queue_entries_backpressures_through_ftq() {
        let config = OutOfOrderConfig {
            fetch_width: NonZeroUsize::new(2).unwrap(),
            fetch_depth: NonZeroUsize::new(8).unwrap(),
            decode_width: NonZeroUsize::new(2).unwrap(),
            fetch_to_decode_delay: 2,
            fetch_queue_entries: NonZeroUsize::new(1).unwrap(),
            ..OutOfOrderConfig::default()
        };
        let mut buffered_in_ftq = false;
        let (cpu, _) = drive_with_config(&[0x00100093, 0x00108093, 0x00108093, 0], config, |cpu| {
            assert!(cpu.fetch_queue.len() <= 1);
            if !cpu.ftq.is_empty() {
                buffered_in_ftq = true;
            }
        });
        assert!(buffered_in_ftq);
        assert_eq!(cpu.arch.registers[1], 3);
        assert_eq!(
            cpu.arch.commits.iter().map(|c| c.pc).collect::<Vec<_>>(),
            [0, 4, 8]
        );
        assert_eq!(cpu.arch.fault.as_ref().unwrap().pc, 12);
    }
}
