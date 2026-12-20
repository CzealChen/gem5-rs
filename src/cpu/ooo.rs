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

#[derive(Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct OutOfOrderConfig {
    pub fetch_depth: NonZeroUsize,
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
}

impl Default for OutOfOrderConfig {
    fn default() -> Self {
        Self {
            fetch_depth: NonZeroUsize::new(2).unwrap(),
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

struct FetchPending {
    id: u64,
    pc: u64,
    prediction: Prediction,
    generation: u64,
    walk: Option<Walk>,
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
    ordered_memory: bool,
    memory_resolved: bool,
    ready: bool,
    commit: Option<riscv::Commit>,
    fault: Option<Fault>,
    effect: Option<MemoryEffect>,
    training: Option<TrainingData>,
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
    walking: bool,
    translated: Option<Result<crate::address::PhysicalAddress, riscv::Fault>>,
}

struct PendingMemory {
    seq: u64,
    pending: Pending,
    physical: crate::address::PhysicalAddress,
}

pub(crate) struct OutOfOrderCore {
    arch: ArchState,
    cycle: crate::clock::CpuClock,
    config: OutOfOrderConfig,
    requests: Requests,
    timing: Timing,
    last_event: u64,
    predictor: Predictor,
    stopped: bool,
    fetch_paused: bool,
    serial_pending: bool,
    fetch_pc: u64,
    fetch_queue: VecDeque<Fetched>,
    fetch_generation: u64,
    fetch_pending: Option<FetchPending>,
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
    data_walks: BTreeMap<u64, DataWalk>,
    pending_sync: Option<(u64, u64)>,
    stores: Stores,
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
            last_event: 0,
            predictor: Predictor::with_kind(
                config.direction_predictor,
                config.btb_entries,
                config.direction_entries,
                config.history_bits,
                config.return_stack_entries,
            ),
            stopped: false,
            serial_pending: false,
            fetch_queue: VecDeque::new(),
            fetch_generation: 0,
            fetch_pending: None,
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
            data_walks: BTreeMap::new(),
            pending_sync: None,
            stores: Stores::default(),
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
        self.rob.clear();
        self.rob_order.clear();
        self.issue_queue.clear();
        self.pending_memory.clear();
        self.pending_sync = None;
        self.serial_pending = false;
        self.fetch_queue.clear();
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
        if self.stopped
            || self.fetch_paused
            || self.serial_pending
            || self.fetch_pending.is_some()
            || self.fetch_queue.len() >= self.config.fetch_depth.get()
        {
            return Ok(());
        }
        let pc = self.fetch_pc;
        if let Some(ready) = self.fetch_lookup_ready {
            if at < ready {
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
                return Ok(());
            }
        }
        let prediction = self.predictor.lookup(pc);
        let translation = self.arch.fetch_translation(pc, at);
        self.begin_fetch_translation(at, pc, prediction, translation, actions);
        Ok(())
    }

    fn begin_fetch_translation(
        &mut self,
        at: u64,
        pc: u64,
        prediction: Prediction,
        translation: Translation,
        actions: &mut Vec<SourceAction>,
    ) {
        match translation {
            Translation::Physical(physical) => {
                let id = self.requests.allocate();
                actions.push(SourceAction::Send {
                    at,
                    id,
                    address: physical,
                    operation: Operation::Fetch { size: 4 },
                });
                self.fetch_pending = Some(FetchPending {
                    id,
                    pc,
                    prediction,
                    generation: self.fetch_generation,
                    walk: None,
                });
                self.fetch_pc = prediction.next;
            }
            Translation::Fault(fault) => {
                self.fetch_queue.push_back(Fetched {
                    pc,
                    prediction,
                    word: Err(isa_fault(fault, None)),
                });
                self.fetch_pc = prediction.next;
            }
            Translation::Walk(walk, physical, operation) => {
                let id = self.requests.allocate();
                actions.push(SourceAction::Send {
                    at,
                    id,
                    address: physical,
                    operation,
                });
                self.fetch_pending = Some(FetchPending {
                    id,
                    pc,
                    prediction,
                    generation: self.fetch_generation,
                    walk: Some(walk),
                });
            }
            Translation::Busy | Translation::Stale => {}
        }
    }

    fn dispatch_step(&mut self, at: u64, actions: &mut Vec<SourceAction>) {
        if self.stopped || self.serial_pending || self.fetch_queue.is_empty() {
            return;
        }
        if self.rob.len() >= self.config.rob_entries.get() {
            return;
        }
        let fetched = self.fetch_queue.front().unwrap().clone();
        let word = match fetched.word {
            Ok(word) => word,
            Err(fault) => {
                self.fetch_queue.pop_front();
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
                        ordered_memory: false,
                        memory_resolved: true,
                        ready: true,
                        commit: None,
                        fault: Some(fault),
                        effect: None,
                        training: None,
                        sync_id: None,
                        exit_code: None,
                        service: None,
                        clock: None,
                        store: None,
                    },
                );
                self.rob_order.push_back(seq);
                return;
            }
        };
        let instruction = Decoded::new(word);
        let serializing = word & 0x7f == 0x73
            || instruction.instruction_fence()
            || (self.arch.experiment.is_some() && crate::m5::Operation::decode(word).is_some());
        if serializing {
            self.fetch_queue.pop_front();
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
                    ordered_memory: false,
                    memory_resolved: true,
                    ready: false,
                    commit: None,
                    fault: None,
                    effect: None,
                    training: None,
                    sync_id: None,
                    exit_code: None,
                    service: None,
                    clock: None,
                    store: None,
                },
            );
            self.rob_order.push_back(seq);
            self.serial_pending = true;
            self.fetch_queue.clear();
            self.fetch_generation = self.fetch_generation.wrapping_add(1);
            self.fetch_lookup_ready = None;
            return;
        }
        if self.issue_queue.len() >= self.config.issue_queue_entries.get() {
            return;
        }
        let destination = instruction.destination();
        if destination.is_some() && self.free_list.is_empty() {
            return;
        }
        let source_arch = instruction.sources;
        let source_phys = source_arch.map(|source| {
            source
                .filter(|register| *register != 0)
                .map(|register| self.rename_map[register])
        });
        for source in source_phys.into_iter().flatten() {
            self.phys_refs[source] += 1;
        }
        self.fetch_queue.pop_front();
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
        let ordered_memory = class == Class::Store || instruction.atomic_kind().is_some();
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
                ordered_memory,
                memory_resolved: !memory,
                ready: false,
                commit: None,
                fault: None,
                effect: None,
                training: None,
                sync_id: None,
                exit_code: None,
                service: None,
                clock: None,
                store: None,
            },
        );
        self.rob_order.push_back(seq);
        self.issue_queue.push(IssueEntry {
            seq,
            pc: fetched.pc,
            word,
            class,
            sources: source_phys,
            prediction: fetched.prediction,
            memory,
            load,
            walking: false,
            translated: None,
        });
        let _ = at;
        let _ = actions;
    }

    fn issue_step(&mut self, at: u64, actions: &mut Vec<SourceAction>) -> Result<(), Fault> {
        let mut issued = 0;
        let mut index = 0;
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
            if load {
                let older_unresolved = self.rob_order.iter().any(|&older| {
                    older < seq
                        && self.rob.get(&older).is_some_and(|entry| {
                            entry.ordered_memory || (entry.memory && !entry.memory_resolved)
                        })
                });
                if older_unresolved {
                    index += 1;
                    continue;
                }
            } else if memory && !head {
                index += 1;
                continue;
            }
            if !memory {
                let entry = self.issue_queue.remove(index);
                let operands = entry
                    .sources
                    .map(|source| source.map_or(0, |phys| self.phys_values[phys]));
                self.release_sources(&entry);
                self.execute_entry(entry, operands)?;
                issued += 1;
                index = 0;
                continue;
            }
            let entry = self.issue_queue[index].clone();
            let operands = entry
                .sources
                .map(|source| source.map_or(0, |phys| self.phys_values[phys]));
            let instruction = Decoded::new(entry.word);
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
                match self.stores.load(physical.0, size, None) {
                    stores::Load::Wait => {
                        index += 1;
                        continue;
                    }
                    stores::Load::Forward { data, .. } => {
                        let response = ResponseResult::ReadData(data.into());
                        let effect = self.arch.memory_effect(&pending, physical, &response);
                        let commit = pending
                            .complete(riscv::Response::from_memory(&response).0)
                            .expect("forwarded load completes");
                        self.issue_queue.remove(index);
                        self.release_sources(&entry);
                        self.complete_register(entry.seq, &commit, None);
                        if let Some(rob) = self.rob.get_mut(&entry.seq) {
                            rob.effect = effect;
                        }
                    }
                    stores::Load::Read => {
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
            } else {
                self.issue_queue.remove(index);
                self.release_sources(&entry);
                self.send_memory(at, entry.seq, pending, physical, actions);
            }
            issued += 1;
            index = 0;
        }
        Ok(())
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

    fn execute_entry(&mut self, entry: IssueEntry, operands: [u64; 2]) -> Result<(), Fault> {
        let instruction = Decoded::new(entry.word);
        let result = instruction.execute(entry.pc, operands);
        match result {
            Ok(Step::Commit(commit)) => {
                self.timing.branches += u64::from(entry.class.control());
                let training = entry.class.control().then(|| {
                    let conditional = entry.class == Class::Branch;
                    let taken = instruction.branch_taken(operands).unwrap_or(true);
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
                self.complete_register(entry.seq, &commit, None);
                if mispredict {
                    self.timing.redirects += 1;
                    self.squash_after(entry.seq, commit.next_pc);
                }
            }
            Ok(Step::Memory(_)) => unreachable!("memory entries are issued separately"),
            Err(fault) => {
                let fault = isa_fault(fault, None);
                self.complete_register(
                    entry.seq,
                    &riscv::Commit {
                        pc: entry.pc,
                        instruction: entry.word,
                        next_pc: entry.pc,
                        register_write: None,
                    },
                    Some(fault),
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
        }
        Some(action)
    }

    fn squash_after(&mut self, seq: u64, new_pc: u64) {
        let mut remaining = Vec::with_capacity(self.issue_queue.len());
        for entry in std::mem::take(&mut self.issue_queue) {
            if entry.seq > seq {
                self.timing.discarded_fetches += 1;
                self.release_sources(&entry);
            } else {
                remaining.push(entry);
            }
        }
        self.issue_queue = remaining;
        let mut removed = Vec::new();
        while let Some(&back) = self.rob_order.back() {
            if back <= seq {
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
        self.pending_memory.retain(|_, memory| memory.seq <= seq);
        self.fetch_queue.clear();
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
                self.predictor.train(
                    entry.pc,
                    training.taken,
                    commit.next_pc,
                    training.conditional,
                    training.prediction,
                    training.return_action,
                );
            }
            if let Some(arch) = entry.rd_arch
                && let Some(old_phys) = entry.old_phys
            {
                let _ = arch;
                self.release_phys(old_phys);
            }
            self.rob_order.pop_front();
            if let Some(store) = buffered_store {
                self.stores.push(at, store.physical.0, store.data);
            }
            if let Some((begin, mut counters)) = self.arch.roi_boundary.take() {
                counters.extend(crate::memory::counters(&self.timing));
                self.roi_boundary = Some((begin, counters));
            }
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
                            self.predictor.rollback_history();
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
        if self
            .fetch_pending
            .as_ref()
            .is_some_and(|pending| pending.id == r.id)
        {
            let pending = self.fetch_pending.take().unwrap();
            match pending.walk {
                None => {
                    if pending.generation == self.fetch_generation && !self.stopped {
                        let (response, target) = riscv::Response::from_memory(&r.result);
                        let word = riscv::finish_fetch(pending.pc, response)
                            .map_err(|fault| isa_fault(fault, target));
                        self.fetch_queue.push_back(Fetched {
                            pc: pending.pc,
                            prediction: pending.prediction,
                            word,
                        });
                    }
                }
                Some(walk) => {
                    if pending.generation != self.fetch_generation || self.stopped {
                        if let Some(machine) = self.arch.machine.as_mut() {
                            machine.cancel_walk(walk, Some(&r.result), at);
                        }
                    } else {
                        let translation = self
                            .arch
                            .machine
                            .as_mut()
                            .unwrap()
                            .resume_walk(walk, &r.result, at);
                        self.begin_fetch_translation(
                            at,
                            pending.pc,
                            pending.prediction,
                            translation,
                            actions,
                        );
                    }
                }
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
            let (response, target) = riscv::Response::from_memory(&r.result);
            let effect = self
                .arch
                .memory_effect(&memory.pending, memory.physical, &r.result);
            let exit = self.exit.take();
            match memory.pending.complete(response) {
                Ok(commit) => {
                    let mut commit = commit;
                    if let Some(entry) = self.rob.get_mut(&memory.seq) {
                        if let Some(phys) = entry.rd_phys
                            && let Some((_, value)) = commit.register_write
                        {
                            self.phys_values[phys] = value;
                            self.phys_ready[phys] = true;
                        }
                        entry.commit = Some(std::mem::replace(
                            &mut commit,
                            riscv::Commit {
                                pc: 0,
                                instruction: 0,
                                next_pc: 0,
                                register_write: None,
                            },
                        ));
                        entry.effect = effect;
                        entry.exit_code = exit;
                        entry.ready = true;
                    }
                }
                Err(fault) => {
                    if let Some(entry) = self.rob.get_mut(&memory.seq) {
                        entry.fault = Some(isa_fault(fault, target));
                        entry.effect = effect;
                        entry.exit_code = exit;
                        entry.ready = true;
                    }
                }
            }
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
            && self.fetch_pending.is_none()
            && self.fetch_lookup_ready.is_none()
            && self.data_walks.is_empty()
            && self.pending_memory.is_empty()
            && self.pending_sync.is_none()
            && self.stores.len() == 0
            && self.stores.inflight.is_none()
            && !self.serial_pending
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
            last_event: saved.last_event,
            predictor: saved.predictor,
            stopped: false,
            fetch_paused: false,
            serial_pending: false,
            fetch_pc: 0,
            fetch_queue: VecDeque::new(),
            fetch_generation: saved.fetch_generation,
            fetch_pending: None,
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
            data_walks: BTreeMap::new(),
            pending_sync: None,
            stores: Stores::default(),
            exit: None,
            roi_boundary: saved.roi_boundary,
            access: self.access.clone(),
        };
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
                        }
                        Ok(false) => (),
                        Err(fault) => {
                            self.stopped = true;
                            actions.push(self.arch.stop_on_fault(fault));
                            return actions;
                        }
                    }
                }
                if let Err(fault) = self.fetch_step(at, &mut actions) {
                    self.stopped = true;
                    actions.push(self.arch.stop_on_fault(fault));
                    return actions;
                }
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
        mut observe: impl FnMut(&mut OutOfOrderCore),
    ) -> (OutOfOrderCore, Vec<(u64, u64, Operation)>) {
        let mut cpu = OutOfOrderCore::configured(
            ArchState::new(0, 256).with_trace(true),
            CpuClock::new(Tick(1)).unwrap(),
            OutOfOrderConfig::default(),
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
                            Operation::Fetch { .. } => {
                                let result = words.get((address.0 / 4) as usize).map_or(
                                    ResponseResult::Fault(TargetFault::Unmapped),
                                    |word| {
                                        ResponseResult::ReadData(word.to_le_bytes().to_vec().into())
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
        assert_eq!(cpu.arch.registers[5], 0);
        assert_eq!(cpu.arch.registers[6], 3);
        assert_eq!(
            cpu.arch.commits.iter().map(|c| c.pc).collect::<Vec<_>>(),
            [0, 8]
        );
        assert_eq!(cpu.arch.fault.as_ref().unwrap().pc, 12);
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
        assert_eq!(cpu.arch.registers[6], 7);
        assert_eq!(
            cpu.arch.commits.iter().map(|c| c.pc).collect::<Vec<_>>(),
            [0, 4, 8]
        );
        assert_eq!(cpu.arch.fault.as_ref().unwrap().pc, 12);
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
