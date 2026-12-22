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

mod commit;
mod frontend;
mod iew;
mod iq;
mod recovery;
use recovery::Redirect;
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
    squash_cycles: u64,
    trap_wait_cycles: u64,
    fetch_trap_wait_cycles: u64,
    squashed: u64,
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
        put("squash_cycles", self.squash_cycles);
        put("trap_wait_cycles", self.trap_wait_cycles);
        put("fetch_trap_wait_cycles", self.fetch_trap_wait_cycles);
        put("squashed", self.squashed);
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
}

impl OutOfOrderConfig {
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
    fault_due: Option<u64>,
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
    trap_ready_at: Option<u64>,
    rename_map: [usize; 32],
    phys_values: Vec<u64>,
    phys_ready: Vec<bool>,
    phys_refs: Vec<usize>,
    free_list: Vec<usize>,
    rob: BTreeMap<u64, RobEntry>,
    rob_order: VecDeque<u64>,
    reclaim: VecDeque<RobEntry>,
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
            trap_ready_at: None,
            rename_map: [0; 32],
            phys_values: vec![0; physical],
            phys_ready: vec![false; physical],
            phys_refs: vec![0; physical],
            free_list: Vec::new(),
            rob: BTreeMap::new(),
            rob_order: VecDeque::new(),
            reclaim: VecDeque::new(),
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
        let mut budget = self.config.fetch_width.get();
        self.complete_fetches(at);
        self.drain_fetch_targets(at, &mut budget);
        if self
            .fetch_pending
            .front()
            .is_some_and(|p| p.fault_due.is_some_and(|due| at < due))
        {
            self.metrics.fetch_trap_wait_cycles += 1;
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
        self.complete_fetches(at);
        self.drain_fetch_targets(at, &mut budget);
        Ok(())
    }

    fn drain_fetch_targets(&mut self, at: u64, budget: &mut usize) {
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
            self.ftq.remove_empty_front();
            *budget -= 1;
        }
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

    fn rename_step(&mut self, at: u64) {
        let limit = self.config.rename_width.get();
        let mut renamed = 0;
        while renamed < limit {
            if self.stopped || self.serial_pending {
                break;
            }
            if self.rob.len() >= self.config.rob_entries.get() {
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
            self.complete_fetches(at);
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
            && self.reclaim.is_empty()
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
                    self.rob.len() + self.reclaim.len(),
                    self.iq.len(),
                    self.lsq.len_loads(),
                    self.lsq.len_stores(),
                    self.stores.len(),
                    self.fetch_queue.len(),
                );
                let level = self.arch.interrupt_lines(at);
                let boundary = self.arch.needs_interrupt_boundary(level);
                let drained = self.reclaim.is_empty()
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
                self.writeback_step(at);
                if let Err(fault) = self.fetch_step(at, &mut actions) {
                    self.stopped = true;
                    actions.push(self.arch.stop_on_fault(fault));
                    return actions;
                }
                self.decode_step(at);
                if !drain_for_interrupt && self.reclaim.is_empty() {
                    self.rename_step(at);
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
                self.reclaim_step();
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
        self.arch.publish_trap_actions(&mut actions);
        actions
    }
}
#[cfg(test)]
mod tests;
