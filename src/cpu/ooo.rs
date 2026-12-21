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

mod store_set;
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

    fn observe(&mut self, rob: usize, issue: usize, stores: usize, fetch: usize) {
        self.rob_occupancy[Self::bucket(rob)] += 1;
        self.issue_queue_occupancy[Self::bucket(issue)] += 1;
        self.store_buffer_occupancy[Self::bucket(stores)] += 1;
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
    pub fetch_width: NonZeroUsize,
    pub dispatch_width: NonZeroUsize,
    pub decode_width: NonZeroUsize,
    pub rename_width: NonZeroUsize,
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
            fetch_width: NonZeroUsize::new(1).unwrap(),
            dispatch_width: NonZeroUsize::new(1).unwrap(),
            decode_width: NonZeroUsize::new(1).unwrap(),
            rename_width: NonZeroUsize::new(1).unwrap(),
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
}

#[derive(Clone, Copy)]
struct TrainingData {
    prediction: Prediction,
    taken: bool,
    conditional: bool,
    return_action: ReturnStackAction,
}

#[derive(Clone)]
struct Fetched {
    pc: u64,
    prediction: Prediction,
    word: Result<u32, Fault>,
}

#[derive(Clone)]
struct DecodedFetch {
    pc: u64,
    prediction: Prediction,
    word: u32,
    fault: Option<Fault>,
    instruction: Option<Decoded>,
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

struct DataWalk {
    seq: u64,
    walk: Walk,
}

struct RobEntry {
    pc: u64,
    word: u32,
    rd_arch: Option<usize>,
    rd_phys: Option<usize>,
    old_phys: Option<usize>,
    serializing: bool,
    memory: bool,
    store_instruction: bool,
    ordered_memory: bool,
    memory_resolved: bool,
    load_access: Option<(crate::address::PhysicalAddress, usize)>,
    ready: bool,
    commit: Option<riscv::Commit>,
    fault: Option<Fault>,
    effect: Option<MemoryEffect>,
    training: Option<TrainingData>,
    branch_history: Option<u64>,
    sync_id: Option<u64>,
    exit_code: Option<u64>,
    service: Option<crate::m5::Operation>,
    clock: Option<crate::machine::ClockSample>,
    store: Option<StoreData>,
}

struct StoreData {
    physical: crate::address::PhysicalAddress,
    data: Vec<u8>,
}

#[derive(Clone)]
struct IssueEntry {
    seq: u64,
    pc: u64,
    word: u32,
    class: Class,
    sources: [Option<usize>; 2],
    prediction: Prediction,
    memory: bool,
    load: bool,
    branch_history: Option<u64>,
    walking: bool,
    translated: Option<Result<crate::address::PhysicalAddress, riscv::Fault>>,
    memory_dependency: Option<u64>,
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
    last_event: u64,
    predictor: Predictor,
    committed_history: u64,
    stopped: bool,
    fetch_paused: bool,
    serial_pending: bool,
    fetch_pc: u64,
    fetch_queue: VecDeque<Fetched>,
    decode_queue: VecDeque<DecodedFetch>,
    fetch_generation: u64,
    fetch_pending: VecDeque<FetchPending>,
    stale_fetches: Vec<FetchPending>,
    fetch_lookup_ready: Option<u64>,
    rename_map: [usize; 32],
    phys_values: Vec<u64>,
    phys_ready: Vec<bool>,
    phys_refs: Vec<usize>,
    free_list: Vec<usize>,
    rob: BTreeMap<u64, RobEntry>,
    rob_order: VecDeque<u64>,
    next_seq: u64,
    issue_queue: Vec<IssueEntry>,
    pending_memory: BTreeMap<u64, PendingMemory>,
    pending_writebacks: BTreeMap<(u64, u64), PendingWriteback>,
    fu_used: [usize; 3],
    alu_busy: Vec<u64>,
    multiply_divide_busy: Vec<u64>,
    load_ports_used: usize,
    store_ports_used: usize,
    data_walks: BTreeMap<u64, DataWalk>,
    pending_sync: Option<(u64, u64)>,
    stores: Stores,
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
        let mut core = Self {
            fetch_paused: false,
            fetch_pc: arch.pc,
            arch,
            cycle,
            config,
            requests: Requests::default(),
            timing: Timing::default(),
            metrics: OutOfOrderMetrics::default(),
            last_event: 0,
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
            fetch_queue: VecDeque::new(),
            decode_queue: VecDeque::new(),
            fetch_generation: 0,
            fetch_pending: VecDeque::new(),
            stale_fetches: Vec::new(),
            fetch_lookup_ready: None,
            rename_map: [0; 32],
            phys_values: vec![0; physical],
            phys_ready: vec![false; physical],
            phys_refs: vec![0; physical],
            free_list: Vec::new(),
            rob: BTreeMap::new(),
            rob_order: VecDeque::new(),
            next_seq: 0,
            issue_queue: Vec::new(),
            pending_memory: BTreeMap::new(),
            pending_writebacks: BTreeMap::new(),
            fu_used: [0; 3],
            alu_busy: vec![0; config.alu_units.get()],
            multiply_divide_busy: vec![0; config.multiply_divide_units.get()],
            load_ports_used: 0,
            store_ports_used: 0,
            data_walks: BTreeMap::new(),
            pending_sync: None,
            stores: Stores::default(),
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
        self.issue_queue.clear();
        self.pending_memory.clear();
        self.pending_sync = None;
        self.serial_pending = false;
        self.discard_fetch_pending();
        self.fetch_queue.clear();
        self.decode_queue.clear();
        self.fetch_generation = self.fetch_generation.wrapping_add(1);
        self.fetch_pc = self.arch.pc;
        self.fetch_lookup_ready = None;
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

    fn release_sources(&mut self, entry: &IssueEntry) {
        for source in entry.sources.into_iter().flatten() {
            self.release_phys(source);
        }
    }

    fn fetch_step(&mut self, at: u64, actions: &mut Vec<SourceAction>) -> Result<(), Fault> {
        if self.stopped {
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
        if !self.fetch_pending.is_empty() {
            self.metrics.fetch_wait_cycles += 1;
            return Ok(());
        }
        let available = self
            .config
            .fetch_depth
            .get()
            .saturating_sub(self.fetch_queue.len() + self.decode_queue.len());
        if available == 0 {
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
        let size = Self::fetch_block_size(pc, max_instructions);
        let prediction = self.predictor.lookup(pc);
        let translation = self.arch.fetch_translation(pc, at);
        if let Some(true) =
            self.begin_fetch_translation(at, pc, prediction, size, translation, actions)
        {
            self.fetch_pc = prediction.next;
        }
        self.complete_fetches();
        Ok(())
    }

    fn fetch_block_size(pc: u64, max_instructions: usize) -> usize {
        let max_bytes = max_instructions.saturating_mul(4).min(16);
        let mut size = 4usize;
        while size < max_bytes && pc.is_multiple_of((size * 2) as u64) {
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
        {
            let pending = self.fetch_pending.pop_front().unwrap();
            self.fetch_queue
                .extend(pending.result.expect("completed fetch"));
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
        if pending.size > 4
            && let riscv::Response::ReadData(bytes) = response
            && bytes.len() >= pending.size
        {
            let mut fetched = Vec::with_capacity(pending.size / 4);
            let mut pc = pending.pc;
            let mut redirected = false;
            for chunk in bytes[..pending.size].as_chunks::<4>().0.iter() {
                let word = u32::from_le_bytes(*chunk);
                let prediction = self.predictor.lookup(pc);
                fetched.push(Fetched {
                    pc,
                    prediction,
                    word: Ok(word),
                });
                if prediction.next != pc.wrapping_add(4) {
                    pc = prediction.next;
                    redirected = true;
                    break;
                }
                pc = pc.wrapping_add(4);
            }
            if !redirected {
                pc = pending.pc.wrapping_add(pending.size as u64);
            }
            self.fetch_pc = pc;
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
        }]);
    }

    fn decode_step(&mut self) {
        for _ in 0..self.config.decode_width.get() {
            let Some(fetched) = self.fetch_queue.pop_front() else {
                break;
            };
            let (word, fault, instruction) = match fetched.word {
                Ok(word) => (word, None, Some(Decoded::new(word))),
                Err(fault) => (0, Some(fault), None),
            };
            self.decode_queue.push_back(DecodedFetch {
                pc: fetched.pc,
                prediction: fetched.prediction,
                word,
                fault,
                instruction,
            });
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
            let fetched = self.decode_queue.front().unwrap().clone();
            if let Some(fault) = fetched.fault.clone() {
                self.metrics.dispatched += 1;
                self.decode_queue.pop_front();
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
                        memory: false,
                        store_instruction: false,
                        ordered_memory: false,
                        memory_resolved: true,
                        load_access: None,
                        ready: true,
                        commit: None,
                        fault: Some(fault),
                        effect: None,
                        training: None,
                        branch_history: None,
                        sync_id: None,
                        exit_code: None,
                        service: None,
                        clock: None,
                        store: None,
                    },
                );
                self.rob_order.push_back(seq);
                dispatched += 1;
                continue;
            }
            let word = fetched.word;
            let instruction = fetched.instruction.as_ref().expect("decoded instruction");
            let serializing = word & 0x7f == 0x73
                || instruction.instruction_fence()
                || (self.arch.experiment.is_some() && crate::m5::Operation::decode(word).is_some());
            if serializing {
                self.metrics.dispatched += 1;
                self.decode_queue.pop_front();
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
                        memory: false,
                        store_instruction: false,
                        ordered_memory: false,
                        memory_resolved: true,
                        load_access: None,
                        ready: false,
                        commit: None,
                        fault: None,
                        effect: None,
                        training: None,
                        branch_history: None,
                        sync_id: None,
                        exit_code: None,
                        service: None,
                        clock: None,
                        store: None,
                    },
                );
                self.rob_order.push_back(seq);
                self.serial_pending = true;
                self.decode_queue.clear();
                self.fetch_queue.clear();
                self.fetch_generation = self.fetch_generation.wrapping_add(1);
                self.fetch_lookup_ready = None;
                break;
            }
            if self.issue_queue.len() >= self.config.issue_queue_entries.get() {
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
            self.decode_queue.pop_front();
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
            let class = instruction.class;
            let memory =
                matches!(class, Class::Load | Class::Store) || instruction.atomic_kind().is_some();
            let load = class == Class::Load;
            let store_instruction = class == Class::Store;
            let ordered_memory = instruction.atomic_kind().is_some();
            let branch_history = if class.control() {
                Some(if class == Class::Branch {
                    self.predictor.speculate_branch(fetched.prediction.taken)
                } else {
                    self.predictor.history_value()
                })
            } else {
                None
            };
            self.rob.insert(
                seq,
                RobEntry {
                    pc: fetched.pc,
                    word,
                    rd_arch: destination,
                    rd_phys,
                    old_phys,
                    serializing: false,
                    memory,
                    store_instruction,
                    ordered_memory,
                    memory_resolved: !memory,
                    load_access: None,
                    ready: false,
                    commit: None,
                    fault: None,
                    effect: None,
                    training: None,
                    branch_history,
                    sync_id: None,
                    exit_code: None,
                    service: None,
                    clock: None,
                    store: None,
                },
            );
            self.rob_order.push_back(seq);
            let memory_dependency = if load || store_instruction {
                let dependency = self.store_set.dispatch(fetched.pc, seq, store_instruction);
                let dependency = dependency.filter(|&dependency| {
                    self.rob.get(&dependency).is_some_and(|entry| {
                        entry.store_instruction && entry.store.is_none() && !entry.ordered_memory
                    })
                });
                if dependency.is_some() {
                    self.metrics.store_set_predictions += 1;
                }
                dependency
            } else {
                None
            };
            self.issue_queue.push(IssueEntry {
                seq,
                pc: fetched.pc,
                word,
                class,
                sources: source_phys,
                prediction: fetched.prediction,
                memory,
                load,
                branch_history,
                walking: false,
                translated: None,
                memory_dependency,
            });
            dispatched += 1;
        }
        let _ = at;
        let _ = actions;
    }

    fn issue_step(&mut self, at: u64, actions: &mut Vec<SourceAction>) -> Result<(), Fault> {
        let mut issued = 0;
        let mut index = 0;
        self.fu_used = [0; 3];
        self.load_ports_used = 0;
        self.store_ports_used = 0;
        while index < self.issue_queue.len() && issued < self.config.issue_width.get() {
            if self.issue_queue[index].walking {
                index += 1;
                continue;
            }
            let operands_ready = self.issue_queue[index]
                .sources
                .iter()
                .all(|source| source.is_none_or(|phys| self.phys_ready[phys]));
            if !operands_ready {
                index += 1;
                continue;
            }
            let seq = self.issue_queue[index].seq;
            let head = self.rob_order.front().copied() == Some(seq);
            let load = self.issue_queue[index].load;
            let memory = self.issue_queue[index].memory;
            let instruction = Decoded::new(self.issue_queue[index].word);
            let atomic = instruction.atomic_kind().is_some();
            let memory_fu = if atomic {
                FuKind::MemoryAtomic
            } else if load {
                FuKind::MemoryLoad
            } else {
                FuKind::MemoryStore
            };
            let fu_kind = if memory {
                memory_fu
            } else {
                match instruction.class {
                    Class::Multiply => FuKind::Multiply,
                    Class::Divide => FuKind::Divide,
                    _ => FuKind::Alu,
                }
            };
            if let Some(dependency) = self.issue_queue[index].memory_dependency {
                let blocked = self.rob.get(&dependency).is_some_and(|entry| {
                    entry.store_instruction && entry.store.is_none() && !entry.ordered_memory
                });
                if blocked {
                    self.metrics.store_set_wait_events += 1;
                    index += 1;
                    continue;
                }
            }
            if load {
                let older_blocked = self.rob_order.iter().any(|&older| {
                    older < seq
                        && self.rob.get(&older).is_some_and(|entry| {
                            entry.ordered_memory
                                || (entry.memory
                                    && !entry.memory_resolved
                                    && !entry.store_instruction)
                                || (self.arch.machine.is_some()
                                    && entry.store_instruction
                                    && entry.store.is_none())
                        })
                });
                if older_blocked {
                    self.metrics.memory_order_wait_events += 1;
                    index += 1;
                    continue;
                }
            } else if memory && !head && (atomic || self.arch.machine.is_some()) {
                index += 1;
                continue;
            }
            if !memory {
                if !self.acquire_fu(fu_kind, at) {
                    self.metrics.fu_wait_events += 1;
                    index += 1;
                    continue;
                }
                let entry = self.issue_queue.remove(index);
                let operands = entry
                    .sources
                    .map(|source| source.map_or(0, |phys| self.phys_values[phys]));
                self.release_sources(&entry);
                self.execute_entry(at, entry, operands)?;
                issued += 1;
                index = 0;
                continue;
            }
            let entry = self.issue_queue[index].clone();
            let operands = entry
                .sources
                .map(|source| source.map_or(0, |phys| self.phys_values[phys]));
            let pending = match instruction.execute(entry.pc, operands) {
                Ok(Step::Memory(pending)) => pending,
                Ok(Step::Commit(commit)) => {
                    self.issue_queue.remove(index);
                    self.release_sources(&entry);
                    self.complete_register(entry.seq, &commit, None);
                    issued += 1;
                    index = 0;
                    continue;
                }
                Err(fault) => {
                    self.issue_queue.remove(index);
                    self.release_sources(&entry);
                    self.complete_register(
                        entry.seq,
                        &riscv::Commit {
                            pc: entry.pc,
                            instruction: entry.word,
                            next_pc: entry.pc,
                            register_write: None,
                        },
                        Some(isa_fault(fault, None)),
                    );
                    issued += 1;
                    index = 0;
                    continue;
                }
            };
            let physical = match entry.translated {
                Some(Ok(physical)) => physical,
                Some(Err(fault)) => {
                    self.issue_queue.remove(index);
                    self.release_sources(&entry);
                    self.complete_register(
                        entry.seq,
                        &riscv::Commit {
                            pc: entry.pc,
                            instruction: entry.word,
                            next_pc: entry.pc,
                            register_write: None,
                        },
                        Some(isa_fault(fault, None)),
                    );
                    issued += 1;
                    index = 0;
                    continue;
                }
                None => match self.arch.data_translation(&pending, at) {
                    Translation::Physical(physical) => physical,
                    Translation::Fault(fault) => {
                        self.issue_queue.remove(index);
                        self.release_sources(&entry);
                        self.complete_register(
                            entry.seq,
                            &riscv::Commit {
                                pc: entry.pc,
                                instruction: entry.word,
                                next_pc: entry.pc,
                                register_write: None,
                            },
                            Some(isa_fault(fault, None)),
                        );
                        issued += 1;
                        index = 0;
                        continue;
                    }
                    Translation::Walk(walk, address, operation) => {
                        let id = self.requests.allocate();
                        actions.push(SourceAction::Send {
                            at,
                            id,
                            address,
                            operation,
                        });
                        self.data_walks.insert(id, DataWalk { seq, walk });
                        if let Some(queued) = self.issue_queue.get_mut(index) {
                            queued.walking = true;
                            queued.translated = None;
                        }
                        issued += 1;
                        index += 1;
                        continue;
                    }
                    Translation::Busy | Translation::Stale => {
                        index += 1;
                        continue;
                    }
                },
            };
            if entry.translated.is_none()
                && let Some(queued) = self.issue_queue.get_mut(index)
            {
                queued.translated = Some(Ok(physical));
            }
            let (_, size, _) = pending.location();
            if load {
                if self.access_policy(physical, size).read != ReadPolicy::Forward && !head {
                    index += 1;
                    continue;
                }
                let resolution = match self.older_store_load(seq, physical.0, size) {
                    stores::Load::Read => self.stores.load(physical.0, size, None),
                    other => other,
                };
                match resolution {
                    stores::Load::Wait => {
                        self.metrics.store_buffer_wait_events += 1;
                        index += 1;
                        continue;
                    }
                    stores::Load::Forward { data, .. } => {
                        if !self.acquire_fu(memory_fu, at) {
                            self.metrics.fu_wait_events += 1;
                            index += 1;
                            continue;
                        }
                        self.metrics.load_forwarded += 1;
                        let response = ResponseResult::ReadData(data.into());
                        let effect = self.arch.memory_effect(&pending, physical, &response);
                        let commit = pending
                            .complete(riscv::Response::from_memory(&response).0)
                            .expect("forwarded load completes");
                        self.issue_queue.remove(index);
                        self.release_sources(&entry);
                        if let Some(rob) = self.rob.get_mut(&entry.seq) {
                            rob.load_access = Some((physical, size));
                        }
                        self.schedule_writeback(
                            at,
                            entry.seq,
                            PendingWriteback {
                                commit,
                                fault: None,
                                effect,
                                exit_code: None,
                            },
                            0,
                        );
                    }
                    stores::Load::Read => {
                        if !self.acquire_fu(memory_fu, at) {
                            self.metrics.fu_wait_events += 1;
                            index += 1;
                            continue;
                        }
                        self.metrics.loads_sent += 1;
                        if let Some(rob) = self.rob.get_mut(&entry.seq) {
                            rob.load_access = Some((physical, size));
                        }
                        self.issue_queue.remove(index);
                        self.release_sources(&entry);
                        self.send_memory(at, entry.seq, pending, physical, actions);
                    }
                }
                issued += 1;
                index = 0;
                continue;
            }
            if self.access_policy(physical, size).write == WritePolicy::Buffered
                && let Access::Write { data, .. } = pending.access()
            {
                if !self.acquire_fu(memory_fu, at) {
                    self.metrics.fu_wait_events += 1;
                    index += 1;
                    continue;
                }
                let data = data.clone();
                let response = ResponseResult::WriteAck;
                let effect = self.arch.memory_effect(&pending, physical, &response);
                let commit = pending
                    .complete(riscv::Response::WriteAck)
                    .expect("buffered store completes");
                self.issue_queue.remove(index);
                self.release_sources(&entry);
                self.complete_register(entry.seq, &commit, None);
                if let Some(rob) = self.rob.get_mut(&entry.seq) {
                    rob.effect = effect;
                    rob.store = Some(StoreData { physical, data });
                    rob.memory_resolved = true;
                }
                self.store_set.issued_store(entry.pc, entry.seq);
                self.memory_order_violation(entry.seq, physical.0, size);
            } else {
                if let Some(rob) = self.rob.get_mut(&entry.seq) {
                    rob.ordered_memory = true;
                }
                if !atomic {
                    self.store_set.issued_store(entry.pc, entry.seq);
                }
                self.memory_order_violation(entry.seq, physical.0, size);
                if !head {
                    index += 1;
                    continue;
                }
                if !self.acquire_fu(memory_fu, at) {
                    self.metrics.fu_wait_events += 1;
                    index += 1;
                    continue;
                }
                self.issue_queue.remove(index);
                self.release_sources(&entry);
                self.send_memory(at, entry.seq, pending, physical, actions);
            }
            issued += 1;
            index = 0;
        }
        if self.issue_queue.is_empty() {
            self.metrics.issue_idle_cycles += 1;
        } else if issued == 0 {
            self.metrics.issue_stalled_cycles += 1;
        }
        Ok(())
    }

    fn memory_order_violation(&mut self, store_seq: u64, address: u64, size: usize) -> bool {
        let start = u128::from(address);
        let end = start + size as u128;
        let victim = self.rob_order.iter().copied().find(|&seq| {
            if seq <= store_seq {
                return false;
            }
            let Some(entry) = self.rob.get(&seq) else {
                return false;
            };
            let Some((load_address, load_size)) = entry.load_access else {
                return false;
            };
            let load_start = u128::from(load_address.0);
            let load_end = load_start + load_size as u128;
            start < load_end && load_start < end
        });
        let Some(victim) = victim else {
            return false;
        };
        let Some((store_pc, pc)) = self
            .rob
            .get(&store_seq)
            .map(|entry| entry.pc)
            .zip(self.rob.get(&victim).map(|entry| entry.pc))
        else {
            return false;
        };
        self.store_set.violation(store_pc, pc);
        self.metrics.memory_order_violations += 1;
        self.squash_from(victim, pc);
        true
    }

    fn older_store_load(&self, seq: u64, address: u64, size: usize) -> stores::Load {
        for older in self.rob_order.iter().rev() {
            if *older >= seq {
                continue;
            }
            let Some(entry) = self.rob.get(older) else {
                continue;
            };
            if !entry.store_instruction {
                continue;
            }
            let Some(store) = &entry.store else {
                continue;
            };
            let start = u128::from(address);
            let end = start + size as u128;
            let store_start = u128::from(store.physical.0);
            let store_end = store_start + store.data.len() as u128;
            if start < store_end && store_start < end {
                if store_start <= start && end <= store_end {
                    let offset = (start - store_start) as usize;
                    return stores::Load::Forward {
                        data: store.data[offset..offset + size].to_vec(),
                        pending: true,
                    };
                }
                return stores::Load::Wait;
            }
        }
        stores::Load::Read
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
        if let Some(entry) = self.rob.get_mut(&seq) {
            entry.memory_resolved = true;
        }
        self.pending_memory.insert(
            id,
            PendingMemory {
                seq,
                pending,
                physical,
            },
        );
    }

    fn complete_register(&mut self, seq: u64, commit: &riscv::Commit, fault: Option<Fault>) {
        let Some(entry) = self.rob.get_mut(&seq) else {
            return;
        };
        entry.memory_resolved = true;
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
                self.complete_register(seq, &writeback.commit, writeback.fault);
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

    fn execute_entry(
        &mut self,
        at: u64,
        entry: IssueEntry,
        operands: [u64; 2],
    ) -> Result<(), Fault> {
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
                if mispredict {
                    self.timing.redirects += 1;
                    self.metrics.branch_redirects += 1;
                    self.squash_after(entry.seq, commit.next_pc);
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

    fn squash_after(&mut self, seq: u64, new_pc: u64) {
        self.squash_window(seq, false, new_pc);
    }

    fn squash_from(&mut self, seq: u64, new_pc: u64) {
        self.squash_window(seq, true, new_pc);
    }

    fn squash_window(&mut self, seq: u64, include: bool, new_pc: u64) {
        if include
            && let Some(history) = self
                .rob
                .range(seq..)
                .find_map(|(_, entry)| entry.branch_history)
        {
            self.predictor.restore_history(history);
        }
        self.store_set.squash(seq, include);
        self.discard_fetch_pending();
        let remove_issue = |entry: &IssueEntry| {
            if include {
                entry.seq >= seq
            } else {
                entry.seq > seq
            }
        };
        let mut remaining = Vec::with_capacity(self.issue_queue.len());
        for entry in std::mem::take(&mut self.issue_queue) {
            if remove_issue(&entry) {
                self.timing.discarded_fetches += 1;
                self.release_sources(&entry);
            } else {
                remaining.push(entry);
            }
        }
        self.issue_queue = remaining;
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
        self.fetch_pc = new_pc;
        self.fetch_generation = self.fetch_generation.wrapping_add(1);
        self.fetch_lookup_ready = None;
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
            if let Some(fault) = entry.fault.take() {
                self.rob_order.pop_front();
                match self.arch.handle_fault(&fault) {
                    Ok(true) => {
                        self.reset_window();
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
            let buffered_store = entry.store.take();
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
            self.rob_order.pop_front();
            if let Some(store) = buffered_store {
                self.metrics.stores_committed += 1;
                self.stores.push(at, store.physical.0, store.data);
            }
            if let Some((begin, mut counters)) = self.arch.roi_boundary.take() {
                counters.extend(crate::memory::counters(&self.timing));
                self.roi_boundary = Some((begin, counters));
            }
            self.metrics.committed += 1;
            committed += 1;
            if self.arch.waiting_since.is_some() {
                self.reset_window();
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
        if self.arch.machine.is_some() && (self.stores.len() > 0 || self.stores.inflight.is_some())
        {
            return Ok(SerializedOutcome::Pending);
        }
        let instruction = Decoded::new(entry.word);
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
                            pending.result = Some(vec![Fetched {
                                pc: pending.pc,
                                prediction: pending.prediction,
                                word: Err(isa_fault(fault, None)),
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
        if let Some(DataWalk { seq, walk }) = self.data_walks.remove(&r.id) {
            let live = !self.stopped
                && self
                    .issue_queue
                    .iter()
                    .any(|entry| entry.seq == seq && entry.walking);
            if !live {
                if let Some(machine) = self.arch.machine.as_mut() {
                    machine.cancel_walk(walk, Some(&r.result), at);
                }
                if let Some(entry) = self.issue_queue.iter_mut().find(|entry| entry.seq == seq) {
                    entry.walking = false;
                }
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
                        self.data_walks.insert(id, DataWalk { seq, walk: next });
                    }
                    Translation::Physical(physical) => {
                        if let Some(entry) =
                            self.issue_queue.iter_mut().find(|entry| entry.seq == seq)
                        {
                            entry.walking = false;
                            entry.translated = Some(Ok(physical));
                        }
                    }
                    Translation::Fault(fault) => {
                        if let Some(entry) =
                            self.issue_queue.iter_mut().find(|entry| entry.seq == seq)
                        {
                            entry.walking = false;
                            entry.translated = Some(Err(fault));
                        }
                    }
                    Translation::Busy | Translation::Stale => {
                        if let Some(entry) =
                            self.issue_queue.iter_mut().find(|entry| entry.seq == seq)
                        {
                            entry.walking = false;
                        }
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
    last_event: u64,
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
    last_event: u64,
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
        !self.stopped
            && self.exit.is_none()
            && self.rob.is_empty()
            && self.issue_queue.is_empty()
            && self.fetch_queue.is_empty()
            && self.decode_queue.is_empty()
            && self.alu_busy.iter().all(|&busy| busy <= self.last_event)
            && self
                .multiply_divide_busy
                .iter()
                .all(|&busy| busy <= self.last_event)
            && self.fetch_pending.is_empty()
            && self.stale_fetches.is_empty()
            && self.fetch_lookup_ready.is_none()
            && self.data_walks.is_empty()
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
        saved.arch.rebind(&mut self.arch, saved.last_event)?;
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
            fetch_queue: VecDeque::new(),
            decode_queue: VecDeque::new(),
            fetch_generation: saved.fetch_generation,
            fetch_pending: VecDeque::new(),
            stale_fetches: Vec::new(),
            fetch_lookup_ready: None,
            rename_map: [0; 32],
            phys_values: vec![0; physical],
            phys_ready: vec![false; physical],
            phys_refs: vec![0; physical],
            free_list: Vec::new(),
            rob: BTreeMap::new(),
            rob_order: VecDeque::new(),
            next_seq: 0,
            issue_queue: Vec::new(),
            pending_memory: BTreeMap::new(),
            pending_writebacks: BTreeMap::new(),
            fu_used: [0; 3],
            alu_busy: vec![0; self.config.alu_units.get()],
            multiply_divide_busy: vec![0; self.config.multiply_divide_units.get()],
            load_ports_used: 0,
            store_ports_used: 0,
            data_walks: BTreeMap::new(),
            pending_sync: None,
            stores: Stores::default(),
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
            SourceEvent::Wake if !self.stopped => {
                if self.arch.waiting_for_interrupt(at) {
                    actions.push(SourceAction::WaitForInterrupt);
                    return actions;
                }
                self.last_event = at;
                self.metrics.cycles += 1;
                self.metrics.observe(
                    self.rob.len(),
                    self.issue_queue.len(),
                    self.stores.len(),
                    self.fetch_queue.len(),
                );
                let level = self.arch.interrupt_lines(at);
                if self.rob.is_empty()
                    && self.pending_memory.is_empty()
                    && self.pending_sync.is_none()
                    && self.arch.needs_interrupt_boundary(level)
                {
                    match self.arch.sample_interrupt(level) {
                        Ok(true) => {
                            self.reset_window();
                            self.predictor.reset();
                            self.committed_history = 0;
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
                self.decode_step();
                self.dispatch_step(at, &mut actions);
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
        mut observe: impl FnMut(&mut OutOfOrderCore),
    ) -> (OutOfOrderCore, Vec<(u64, u64, Operation)>) {
        let mut cpu = OutOfOrderCore::configured(
            ArchState::new(0, 256).with_trace(true),
            CpuClock::new(Tick(1)).unwrap(),
            config,
        );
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
                            Operation::Atomic { .. } => (
                                7,
                                ResponseResult::ReadData(41u64.to_le_bytes().to_vec().into()),
                            ),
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
                if cpu.rob.get(&2).is_some_and(|entry| entry.store.is_some())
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
                if cpu.rob.get(&2).is_some_and(|entry| entry.store.is_some())
                    && cpu.rob.get(&3).is_some_and(|entry| entry.ready)
                {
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
                if cpu.rob.get(&3).is_some_and(|entry| entry.store.is_none())
                    && cpu
                        .rob
                        .get(&4)
                        .is_some_and(|entry| entry.load_access.is_some())
                {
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
                if cpu.rob.get(&5).is_some_and(|entry| entry.store.is_none())
                    && cpu
                        .rob
                        .get(&6)
                        .is_some_and(|entry| entry.load_access.is_some())
                {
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
}
