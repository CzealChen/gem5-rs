//! Each wake advances the five latches once, oldest instruction first.
use super::*;
use crate::observation::MemoryEffect;
use riscv::{Class, Decoded};

mod frontend;
mod metrics;
mod predictor;
mod stores;
mod translation;
use frontend::{Fetch, Frontend};
pub(crate) use predictor::DirectionPredictorKind;
#[cfg(test)]
use predictor::PredictionContext;
use predictor::{Prediction, Predictor};

#[derive(Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct PipelineConfig {
    pub fetch_depth: std::num::NonZeroUsize,
    pub fetch_buffer_entries: Option<std::num::NonZeroUsize>,
    pub suspend_idle: bool,
    pub mem_load_bypass: bool,
    pub store_capacity: usize,
    pub store_lookup_cycles: u32,
    pub btb_entries: usize,
    pub direction_entries: usize,
    pub return_stack_entries: usize,
    pub history_bits: u8,
    pub direction_predictor: DirectionPredictorKind,
    pub lookup_cycles: u32,
    pub feedback_cycles: u32,
    pub lookup_interval: std::num::NonZeroU32,
    pub alu_cycles: std::num::NonZeroU32,
    pub multiply_cycles: std::num::NonZeroU32,
    pub divide_cycles: std::num::NonZeroU32,
}
impl Default for PipelineConfig {
    fn default() -> Self {
        Self {
            fetch_depth: std::num::NonZeroUsize::MIN,
            fetch_buffer_entries: None,
            btb_entries: 0,
            direction_entries: 0,
            return_stack_entries: 0,
            history_bits: 0,
            direction_predictor: DirectionPredictorKind::Gshare,
            mem_load_bypass: true,
            store_capacity: 0,
            store_lookup_cycles: 0,
            suspend_idle: false,
            lookup_cycles: 0,
            feedback_cycles: 0,
            lookup_interval: std::num::NonZeroU32::MIN,
            alu_cycles: std::num::NonZeroU32::MIN,
            multiply_cycles: std::num::NonZeroU32::new(3).unwrap(),
            divide_cycles: std::num::NonZeroU32::new(16).unwrap(),
        }
    }
}

impl PipelineConfig {
    pub fn is_reference(&self) -> bool {
        *self == Self::default()
    }
    pub fn fetch_slots(&self) -> usize {
        self.fetch_buffer_entries.unwrap_or(self.fetch_depth).get()
    }
    pub fn request_window(
        &self,
        sv39: Option<crate::machine::Sv39Config>,
    ) -> Result<std::num::NonZeroUsize, &'static str> {
        let data_slots = if self.store_capacity == 0 { 1 } else { 2 };
        self.fetch_depth
            .max(std::num::NonZeroUsize::new(data_slots).unwrap())
            .checked_add(sv39.map_or(0, |config| config.walkers.get()))
            .ok_or("CPU request window overflow")
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Training {
    return_action: riscv::ReturnStackAction,
    prediction: Prediction,
    taken: bool,
    conditional: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
enum ValueKind {
    Alu,
    Load,
}

#[derive(Clone, Copy)]
enum Bypass {
    Mem(ValueKind),
    Wb(ValueKind),
}

#[derive(Clone, Copy)]
struct Producer {
    rd: usize,
    value: u64,
    kind: ValueKind,
}

#[derive(Default)]
struct Forwarding {
    mem: Option<Producer>,
    wb: Option<(usize, ValueKind)>,
}

impl Forwarding {
    fn resolve(
        &self,
        instruction: &Decoded,
        registers: &[u64; 32],
    ) -> ([u64; 2], [Option<Bypass>; 2]) {
        let operands = instruction.sources.map(|source| {
            let Some(rd) = source.filter(|rd| *rd != 0) else {
                return (0, None);
            };
            if let Some(p) = self.mem.filter(|p| p.rd == rd) {
                (p.value, Some(Bypass::Mem(p.kind)))
            } else {
                let path = self
                    .wb
                    .filter(|(reg, _)| *reg == rd)
                    .map(|(_, kind)| Bypass::Wb(kind));
                (registers[rd], path)
            }
        });
        (operands.map(|o| o.0), operands.map(|o| o.1))
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
enum ResultSlot {
    Privileged(crate::machine::PrivilegedCommit),
    Store(Pending, PhysicalAddress),
    Plain(
        riscv::Commit,
        Option<MemoryEffect>,
        ValueKind,
        Option<Training>,
    ),
    Exit(riscv::Commit, Option<MemoryEffect>, u64),
    Service(u64, crate::m5::Operation),
    Fault(Fault),
}

#[derive(serde::Serialize, serde::Deserialize)]
struct StoreLookup {
    pending: Pending,
    physical: PhysicalAddress,
    ready: u64,
    result: stores::Load,
}

#[derive(serde::Serialize, serde::Deserialize)]
enum Mem {
    #[serde(skip)]
    Synchronizing(u64, riscv::Commit),
    Deferred(Pending, PhysicalAddress),
    Lookup(Pending, u64),
    StoreLookup(StoreLookup),
    #[serde(skip)]
    Walk(u64, Walk, Pending),
    Ready(ResultSlot),
    #[serde(skip)]
    Waiting(u64, Pending, PhysicalAddress, u64),
}

#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
struct IdleSpan {
    valid: [bool; 5],
    waiting: [bool; 5],
    dependency: bool,
    frontend: frontend::Occupancy,
    front_ready: bool,
    commit_slot: metrics::CommitSlot,
}

#[derive(serde::Serialize, serde::Deserialize)]
enum Stall {
    Synchronizing,
    Arithmetic,
    None,
    Fetch,
    Data,
    LoadUse,
    Control,
}

impl Stall {
    fn charge(&self, timing: &mut Timing, ticks: u64) {
        match self {
            Stall::Synchronizing => timing.instruction_sync_ticks += ticks,
            Stall::Fetch => timing.fetch_stall_ticks += ticks,
            Stall::Data => timing.data_stall_ticks += ticks,
            Stall::LoadUse => timing.load_use_stall_ticks += ticks,
            Stall::Control => timing.control_stall_ticks += ticks,
            Stall::Arithmetic => timing.arithmetic_stall_ticks += ticks,
            Stall::None => (),
        }
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) struct FiveStageCore {
    arch: ArchState,
    cycle: crate::clock::CpuClock,
    requests: Requests,
    timing: Timing,
    last_event: u64,
    #[serde(skip)]
    fetch_paused: bool,
    fetch_pc: u64,
    frontend: Frontend,
    fetch_translations: translation::FetchTranslations,
    #[serde(skip)]
    stores: stores::Stores,
    #[serde(skip)]
    access: std::sync::Arc<crate::memory::access::PortAccess>,
    predictor: Predictor,
    config: PipelineConfig,
    execute_ready: Option<u64>,
    sleeping: Option<IdleSpan>,
    decode: Option<Fetch>,
    execute: Option<(u64, Prediction, Result<Decoded, Fault>)>,
    memory: Option<Mem>,
    wb: Option<ResultSlot>,
    exit: Option<u64>,
    stopped: bool,
    stall: Stall,
    recovering: bool,
    metrics: metrics::Metrics,
    roi_boundary: Option<(bool, crate::memory::Counters)>,
}

impl FiveStageCore {
    #[cfg(test)]
    pub(crate) fn new(arch: ArchState, cycle: crate::clock::CpuClock) -> Self {
        Self::configured(arch, cycle, PipelineConfig::default())
    }
    pub(crate) fn configured(
        arch: ArchState,
        cycle: crate::clock::CpuClock,
        config: PipelineConfig,
    ) -> Self {
        Self {
            fetch_paused: false,
            fetch_pc: arch.pc,
            arch,
            cycle,
            requests: Requests::default(),
            timing: Timing::default(),
            last_event: 0,
            frontend: Frontend::default(),
            fetch_translations: Default::default(),
            stores: stores::Stores::default(),
            access: Default::default(),
            predictor: Predictor::with_kind(
                config.direction_predictor,
                config.btb_entries,
                config.direction_entries,
                config.history_bits,
                config.return_stack_entries,
            ),
            config,
            execute_ready: None,
            sleeping: None,
            decode: None,
            execute: None,
            memory: None,
            wb: None,
            exit: None,
            stopped: false,
            stall: Stall::None,
            recovering: false,
            metrics: metrics::Metrics::default(),
            roi_boundary: None,
        }
    }

    pub(crate) fn with_access(
        mut self,
        access: std::sync::Arc<crate::memory::access::PortAccess>,
    ) -> Self {
        self.access = access;
        self
    }

    fn resolve_prediction(&mut self, at: u64, predicted: u64, pc: u64) {
        if predicted == pc {
            return;
        }
        self.metrics
            .redirect(at, self.arch.committed + u64::from(self.wb.is_some()) + 2);
        self.metrics.add(
            metrics::Counter::WrongPathFetches,
            self.frontend.requests_on_path()
                + u64::from(
                    self.decode
                        .as_ref()
                        .is_some_and(|(pc, _, _)| pc.is_multiple_of(4)),
                ),
        );
        self.recovering = true;
        self.timing.redirects += 1;
        self.flush_to(pc);
    }

    fn flush_for_trap(&mut self) {
        self.recovering = false;
        self.metrics.cancel_recoveries();
        self.predictor.rollback_history();
        self.flush_to(self.arch.pc);
    }

    fn flush_to(&mut self, pc: u64) {
        let decoded = self.decode.take().is_some();
        let executing = self.execute.take().is_some();
        self.execute_ready = None;
        self.metrics.flushed[0] |= self.frontend.buffered();
        self.metrics.flushed[1] |= decoded;
        self.metrics.flushed[2] |= executing;
        self.timing.discarded_fetches +=
            u64::from(decoded) + u64::from(executing) + self.frontend.redirect() as u64;
        self.fetch_pc = pc;
    }

    fn writeback(
        &mut self,
        at: u64,
        slot: ResultSlot,
        forwarding: &mut Forwarding,
    ) -> Result<Option<SourceAction>, Fault> {
        let mut resolved = None;
        let mut clock = None;
        let (commit, effect, service, exit, kind) = match slot {
            ResultSlot::Plain(commit, effect, kind, training) => {
                resolved = training.map(|training| (commit.pc, commit.next_pc, training));
                (commit, effect, None, None, kind)
            }
            ResultSlot::Store(pending, physical) => {
                let Access::Write { data, .. } = pending.access() else {
                    unreachable!()
                };
                let effect = self
                    .arch
                    .memory_effect(&pending, physical, &ResponseResult::WriteAck);
                self.stores.push(at, physical.0, data.clone());
                self.metrics.store_retired();
                let commit = pending
                    .complete(riscv::Response::WriteAck)
                    .expect("validated RAM store");
                (commit, effect, None, None, ValueKind::Alu)
            }
            ResultSlot::Exit(commit, effect, code) => {
                (commit, effect, None, Some(code), ValueKind::Alu)
            }
            ResultSlot::Privileged(prepared) => {
                let counters = self.arch.counters(at, self.cycle);
                let refetch = prepared.effect.refetch();
                let machine = self.arch.machine.as_mut().expect("privileged instruction");
                let (commit, sampled) = prepared.commit(machine, counters);
                clock = sampled;
                if refetch || commit.next_pc != commit.pc.wrapping_add(4) {
                    self.predictor.rollback_history();
                    self.flush_to(commit.next_pc);
                }
                (commit, None, None, None, ValueKind::Alu)
            }
            ResultSlot::Fault(fault) => {
                if self.arch.handle_fault(&fault)? {
                    self.metrics.flushed[4] = true;
                    self.flush_for_trap();
                    return Ok(None);
                }
                return Err(fault);
            }
            ResultSlot::Service(pc, op) => (
                self.arch.service(at, pc, op)?,
                None,
                Some(op),
                None,
                ValueKind::Alu,
            ),
        };
        forwarding.wb = commit.register_write.map(|(rd, _)| (rd, kind));
        self.arch
            .retire(at, commit, effect, &self.timing, service, clock)?;
        if let Some((pc, target, training)) = resolved {
            self.predictor.train(
                pc,
                training.taken,
                target,
                training.conditional,
                training.prediction,
                training.return_action,
            );
        }
        self.metrics.advanced[4] = true;
        self.metrics.retire(
            at,
            self.arch.committed,
            self.cycle.period().0,
            matches!(
                service,
                Some(crate::m5::Operation::WorkBegin | crate::m5::Operation::WorkEnd)
            ),
        );
        if let Some((begin, mut counters)) = self.arch.roi_boundary.take() {
            counters.extend(self.metrics.counters());
            self.roi_boundary = Some((begin, counters));
        }
        Ok(self.arch.retirement_stop(exit))
    }

    fn execute_stage(
        &mut self,
        at: u64,
        pc: u64,
        prediction: Prediction,
        word: Result<Decoded, Fault>,
        forwarding: &Forwarding,
        actions: &mut Vec<SourceAction>,
    ) -> Mem {
        self.recovering = false;
        let instruction = match word {
            Ok(instruction) => instruction,
            Err(fault) => return Mem::Ready(ResultSlot::Fault(fault)),
        };
        if self.arch.experiment.is_some()
            && let Some(service) = crate::m5::Operation::decode(instruction.word)
        {
            self.resolve_prediction(at, prediction.next, pc.wrapping_add(4));
            return Mem::Ready(ResultSlot::Service(pc, service));
        }
        if instruction.word & 0x7f == 0x73
            && let Some(machine) = &self.arch.machine
            && let Some(result) = machine.prepare(
                pc,
                instruction.word,
                &self.arch.registers,
                self.arch.counters(at, self.cycle),
            )
        {
            return Mem::Ready(match result {
                Ok(prepared) => {
                    if !prepared.effect.refetch() {
                        self.resolve_prediction(at, prediction.next, prepared.commit.next_pc);
                    }
                    ResultSlot::Privileged(prepared)
                }
                Err(fault) => ResultSlot::Fault(isa_fault(fault, None)),
            });
        }
        let (operands, paths) = forwarding.resolve(&instruction, &self.arch.registers);
        let result = instruction.execute(pc, operands);
        if result.is_ok() {
            self.metrics.bypass(instruction.class, paths);
        }
        match result {
            Ok(Step::Commit(commit)) => {
                if instruction.instruction_fence() {
                    self.flush_to(commit.next_pc);
                    self.predictor.reset();
                    self.timing.instruction_syncs += 1;
                    let id = self.requests.next_id;
                    actions.push(self.requests.synchronize_instructions());
                    return Mem::Synchronizing(id, commit);
                }
                self.timing.branches += u64::from(instruction.class.control());
                match instruction.class {
                    Class::Branch => {
                        self.metrics.add(metrics::Counter::ConditionalBranches, 1);
                        self.metrics.add(
                            metrics::Counter::ConditionalRedirects,
                            u64::from(commit.next_pc != prediction.next),
                        );
                    }
                    Class::Jal => self.metrics.add(metrics::Counter::Jal, 1),
                    Class::Jalr => self.metrics.add(metrics::Counter::Jalr, 1),
                    _ => (),
                }
                let training = instruction.class.control().then(|| {
                    let conditional = instruction.class == Class::Branch;
                    let taken = instruction.branch_taken(operands).unwrap_or(true);
                    self.metrics.prediction(prediction, taken, commit.next_pc);
                    Training {
                        conditional,
                        taken,
                        prediction,
                        return_action: instruction.return_stack_action(),
                    }
                });
                if let Some(training) = &training
                    && training.conditional
                {
                    self.predictor.speculate_history(training.taken);
                }
                self.resolve_prediction(at, prediction.next, commit.next_pc);
                Mem::Ready(ResultSlot::Plain(commit, None, ValueKind::Alu, training))
            }
            Ok(Step::Memory(pending)) => {
                self.resolve_prediction(at, prediction.next, pc.wrapping_add(4));
                let Some(ready) = self.arch.lookup_tick(at, self.cycle, pending.location().2)
                else {
                    return Mem::Ready(ResultSlot::Fault(Fault {
                        reason: "data lookup tick overflow".into(),
                        pc: pending.pc(),
                        addr: None,
                        architectural: None,
                    }));
                };
                self.translate_data(at, pending, ready, actions)
            }
            Err(fault) => Mem::Ready(ResultSlot::Fault(isa_fault(fault, None))),
        }
    }

    fn issue_memory(
        &mut self,
        at: u64,
        pending: Pending,
        physical: PhysicalAddress,
        actions: &mut Vec<SourceAction>,
    ) -> Mem {
        let address = physical.0;
        let (_, size, _) = pending.location();
        use crate::memory::access::{AccessSpan, ReadPolicy, WritePolicy};
        let policy = AccessSpan::new(physical, size)
            .map(|span| self.access.policy(span))
            .unwrap_or_default();
        if self.config.store_capacity != 0
            && policy.write == WritePolicy::Buffered
            && matches!(pending.access(), Access::Write { .. })
        {
            return Mem::Ready(ResultSlot::Store(pending, physical));
        }
        let retiring = match &self.wb {
            Some(ResultSlot::Store(store, physical)) => match store.access() {
                Access::Write { data, .. } => Some((physical.0, data.as_slice())),
                _ => unreachable!(),
            },
            _ => None,
        };
        if self.stores.len() != 0 || retiring.is_some() {
            if policy.read != ReadPolicy::Forward
                || !matches!(pending.access(), Access::Read { .. })
            {
                self.metrics.add(metrics::Counter::StoreOrderWait, 1);
                return Mem::Deferred(pending, physical);
            }
            let Some(ready) = self
                .cycle
                .after_cycles(
                    crate::clock::Tick(at),
                    u64::from(self.config.store_lookup_cycles),
                )
                .map(|t| t.0)
            else {
                return Mem::Ready(ResultSlot::Fault(Fault {
                    reason: "store lookup tick overflow".into(),
                    pc: pending.pc(),
                    addr: Some(address),
                    architectural: None,
                }));
            };
            self.metrics.add(metrics::Counter::StoreLookupStarted, 1);
            let lookup = StoreLookup {
                result: self.stores.load(address, size, retiring),
                pending,
                physical,
                ready,
            };
            if ready == at {
                return self.finish_store_lookup(at, lookup, actions);
            }
            if matches!(lookup.result, stores::Load::Wait) {
                self.metrics.add(metrics::Counter::StorePartialWait, 1);
            }
            return Mem::StoreLookup(lookup);
        }
        let id = self.requests.next_id;
        actions.push(self.requests.send_data(at, physical, &pending));
        Mem::Waiting(id, pending, physical, at)
    }

    fn finish_store_lookup(
        &mut self,
        at: u64,
        lookup: StoreLookup,
        actions: &mut Vec<SourceAction>,
    ) -> Mem {
        let StoreLookup {
            pending,
            physical,
            result,
            ..
        } = lookup;
        match result {
            stores::Load::Wait => {
                self.metrics.add(metrics::Counter::StorePartialWait, 1);
                Mem::Deferred(pending, physical)
            }
            stores::Load::Forward {
                data,
                pending: from_pending,
            } => {
                self.metrics.add(
                    metrics::Counter::StorePendingForwarded,
                    u64::from(from_pending),
                );
                self.metrics.store_forwarded();
                let response = ResponseResult::ReadData(data.into());
                let effect = self.arch.memory_effect(&pending, physical, &response);
                let commit = pending
                    .complete(riscv::Response::from_memory(&response).0)
                    .expect("complete forwarded load");
                Mem::Ready(ResultSlot::Plain(commit, effect, ValueKind::Load, None))
            }
            stores::Load::Read => {
                let id = self.requests.next_id;
                actions.push(self.requests.send_data(at, physical, &pending));
                Mem::Waiting(id, pending, physical, at)
            }
        }
    }

    fn depends_on(&self, destination: Option<usize>) -> bool {
        self.execute
            .as_ref()
            .and_then(|(_, _, instruction)| instruction.as_ref().ok())
            .is_some_and(|instruction| destination.is_some_and(|rd| instruction.reads(rd)))
    }

    fn idle_span(&self) -> Option<IdleSpan> {
        self.sleeping.or_else(|| {
            self.arch
                .waiting_since
                .map(|_| self.stage_state(self.last_event))
        })
    }

    fn stage_state(&self, at: u64) -> IdleSpan {
        let valid = [
            self.frontend.ready(at) || self.frontend.waiting(at),
            self.decode.is_some(),
            self.execute.is_some(),
            self.memory.is_some(),
            self.wb.is_some(),
        ];
        let waiting = [
            self.frontend.waiting(at),
            false,
            false,
            matches!(
                self.memory,
                Some(Mem::Waiting(..) | Mem::Lookup(..) | Mem::Walk(..) | Mem::StoreLookup(_))
            ),
            false,
        ];
        let dependency = matches!(&self.memory, Some(Mem::Waiting(_, p, ..) | Mem::StoreLookup(StoreLookup { pending: p, .. })) if self.depends_on(p.load_destination()));
        IdleSpan {
            valid,
            waiting,
            dependency,
            frontend: self
                .frontend
                .occupancy(self.config.fetch_depth.get(), self.config.fetch_slots()),
            front_ready: self.frontend.ready(at),
            commit_slot: if matches!(self.wb, Some(ResultSlot::Store(..)))
                && self.stores.len() >= self.config.store_capacity
            {
                metrics::CommitSlot::StoreFull
            } else if waiting[3] {
                metrics::CommitSlot::DataWait
            } else if matches!(self.memory, Some(Mem::Synchronizing(..))) {
                metrics::CommitSlot::Synchronizing
            } else if self.execute.is_none() && self.decode.is_none() && !self.frontend.ready(at) {
                metrics::CommitSlot::Frontend
            } else {
                metrics::CommitSlot::Pipeline
            },
        }
    }

    fn edge(&mut self, at: u64, actions: &mut Vec<SourceAction>) -> Result<(), Fault> {
        self.stall.charge(&mut self.timing, at - self.last_event);
        self.last_event = at;
        if self.arch.waiting_for_interrupt(at) {
            actions.push(SourceAction::WaitForInterrupt);
            return Ok(());
        }
        let mut forwarding = Forwarding::default();
        let blocked_wb = match self.wb {
            Some(ResultSlot::Store(..)) => {
                let full = self.stores.len() >= self.config.store_capacity;
                self.metrics
                    .add(metrics::Counter::StoreFull, u64::from(full));
                full
            }
            Some(ResultSlot::Privileged(ref prepared))
                if prepared.commit.instruction == 0x1050_0073 =>
            {
                self.stores.len() != 0
            }
            Some(ResultSlot::Fault(_) | ResultSlot::Exit(..) | ResultSlot::Service(..)) => {
                let waiting = self.stores.len() != 0;
                self.metrics
                    .add(metrics::Counter::StoreOrderWait, u64::from(waiting));
                waiting
            }
            _ => false,
        };
        if !blocked_wb && let Some(slot) = self.wb.take() {
            if let Some(stop) = self.writeback(at, slot, &mut forwarding)? {
                actions.push(stop);
                self.stopped = true;
                return Ok(());
            }
            if self.arch.waiting_since.is_some() {
                self.predictor.rollback_history();
                self.flush_to(self.arch.pc);
                self.stall = Stall::None;
                actions.push(SourceAction::WaitForInterrupt);
                return Ok(());
            }
        }
        if let Some(write) = self.drain_store(at) {
            actions.push(write);
        }
        match self.memory.take() {
            Some(Mem::StoreLookup(lookup)) => {
                self.metrics.add(metrics::Counter::StoreLookupWait, 1);
                self.memory = Some(if at >= lookup.ready {
                    self.finish_store_lookup(at, lookup, actions)
                } else {
                    if matches!(lookup.result, stores::Load::Wait) {
                        self.metrics.add(metrics::Counter::StorePartialWait, 1);
                    }
                    Mem::StoreLookup(lookup)
                });
            }
            memory => {
                self.memory = match memory {
                    Some(Mem::Deferred(p, pa)) => Some(self.issue_memory(at, p, pa, actions)),
                    Some(Mem::Lookup(p, ready)) => Some(self.translate_data(at, p, ready, actions)),
                    other => other,
                };
                if let Some(Mem::Ready(ResultSlot::Plain(commit, _, kind, _))) = &self.memory {
                    forwarding.mem = commit.register_write.map(|(rd, value)| Producer {
                        rd,
                        value,
                        kind: *kind,
                    });
                }
                if self.wb.is_none()
                    && matches!(self.memory, Some(Mem::Ready(_)))
                    && let Some(Mem::Ready(result)) = self.memory.take()
                {
                    self.metrics.advanced[3] = true;
                    self.wb = Some(result);
                }
            }
        }
        let ready_dependency = forwarding.mem.is_some_and(|producer| {
            producer.kind == ValueKind::Load && self.depends_on(Some(producer.rd))
        });
        let load_interlock =
            !self.config.mem_load_bypass && self.memory.is_none() && ready_dependency;
        if self.memory.is_none() {
            let serialized = matches!(
                self.wb,
                Some(
                    ResultSlot::Service(..)
                        | ResultSlot::Privileged(_)
                        | ResultSlot::Fault(_)
                        | ResultSlot::Exit(..)
                )
            );
            self.metrics.add(
                metrics::Counter::ExecutionSerialized,
                u64::from(serialized && self.execute.is_some()),
            );
            let budget_boundary = self.wb.is_some() && self.arch.budget_reached(1);
            let fence_wait = (self.stores.len() != 0
                || matches!(self.wb, Some(ResultSlot::Store(..))))
                && self
                    .execute
                    .as_ref()
                    .is_some_and(|(_, _, d)| d.as_ref().is_ok_and(|d| d.fence()));
            if !serialized && fence_wait {
                self.metrics.add(metrics::Counter::StoreOrderWait, 1);
            }
            let level = self.arch.interrupt_lines(at);
            let boundary = self.arch.needs_interrupt_boundary(level);
            if boundary && self.wb.is_none() && self.arch.sample_interrupt(level)? {
                self.flush_for_trap();
            }
            let privilege_wait = self.wb.is_some()
                && self.arch.machine.is_some()
                && self
                    .execute
                    .as_ref()
                    .is_some_and(|(_, _, d)| d.as_ref().is_ok_and(|d| d.word & 0x7f == 0x73));
            let issue = !(load_interlock
                || serialized
                || budget_boundary
                || fence_wait
                || privilege_wait
                || boundary && self.wb.is_some());
            if let Some((pc, _, decoded)) = &self.execute
                && (matches!(&self.wb, Some(ResultSlot::Privileged(p)) if riscv::isa::is_csr(p.commit.instruction))
                    || privilege_wait && decoded.as_ref().is_ok_and(|d| riscv::isa::is_csr(d.word)))
            {
                self.timing.csr_serialization_ticks = self
                    .timing
                    .csr_serialization_ticks
                    .checked_add(self.cycle.period().0)
                    .ok_or_else(|| Fault {
                        reason: "CSR serialization tick overflow".into(),
                        pc: *pc,
                        addr: None,
                        architectural: None,
                    })?;
            }
            if issue
                && self.execute_ready.is_none()
                && let Some((pc, _, Ok(d))) = &self.execute
                && let cycles = match d.class {
                    Class::Alu => self.config.alu_cycles,
                    Class::Multiply => self.config.multiply_cycles,
                    Class::Divide => self.config.divide_cycles,
                    _ => std::num::NonZeroU32::MIN,
                }
                && cycles.get() > 1
            {
                self.execute_ready = Some(
                    self.cycle
                        .after_cycles(crate::clock::Tick(at), u64::from(cycles.get() - 1))
                        .map(|t| t.0)
                        .ok_or_else(|| Fault {
                            reason: "arithmetic completion tick overflow".into(),
                            pc: *pc,
                            addr: None,
                            architectural: None,
                        })?,
                );
            }
            if issue
                && self.execute_ready.is_none_or(|ready| at >= ready)
                && let Some((pc, prediction, word)) = self.execute.take()
            {
                self.execute_ready = None;
                self.metrics.advanced[2] = true;
                self.memory =
                    Some(self.execute_stage(at, pc, prediction, word, &forwarding, actions));
            }
            if self.execute.is_none() {
                self.metrics.advanced[1] = self.decode.is_some();
                self.metrics.advanced[0] = self.frontend.ready(at);
                self.execute = self
                    .decode
                    .take()
                    .map(|(pc, prediction, word)| (pc, prediction, word.map(Decoded::new)));
                self.decode = self.frontend.pop(at);
            }
        }
        self.advance_fetch_lookups(at, actions);
        let synchronizing = matches!(self.memory, Some(Mem::Synchronizing(..)));
        if !synchronizing
            && !self.fetch_paused
            && self
                .frontend
                .has_capacity(self.config.fetch_depth.get(), self.config.fetch_slots())
        {
            match self.frontend.lookup_status(at) {
                frontend::Lookup::Interval => {
                    self.metrics.add(metrics::Counter::FetchIntervalWait, 1)
                }
                frontend::Lookup::Target => self.metrics.add(metrics::Counter::FetchTargetWait, 1),
                frontend::Lookup::Ready => {
                    let pc = self.fetch_pc;
                    let prediction = self.predictor.lookup(pc);
                    let ready = self.frontend.reserve_lookup(
                        at,
                        self.cycle,
                        self.config,
                        pc,
                        prediction,
                    )?;
                    self.fetch_pc = prediction.next;
                    self.start_fetch(at, pc, prediction, ready, actions);
                }
            }
        }
        if ready_dependency && !self.metrics.advanced[2] {
            self.metrics.add(metrics::Counter::LoadReadyBlocked, 1);
        }
        self.stall = if load_interlock {
            Stall::LoadUse
        } else if let Some(
            Mem::Waiting(_, pending, ..) | Mem::StoreLookup(StoreLookup { pending, .. }),
        ) = &self.memory
        {
            if self.depends_on(pending.load_destination()) {
                Stall::LoadUse
            } else {
                Stall::Data
            }
        } else if matches!(self.memory, Some(Mem::Walk(..) | Mem::Lookup(..))) {
            Stall::Data
        } else if synchronizing {
            Stall::Synchronizing
        } else if self.execute_ready.is_some() {
            Stall::Arithmetic
        } else if self.recovering {
            Stall::Control
        } else if self.decode.is_none() && self.frontend.waiting(at) {
            Stall::Fetch
        } else {
            Stall::None
        };
        let response_required_to_progress = matches!(self.memory, Some(Mem::Waiting(..)))
            || (self.memory.is_none()
                && self.execute.is_none()
                && self.decode.is_none()
                && !self.frontend.ready(at)
                && !self.arch.has_interrupt_sources());
        if self.config.suspend_idle
            && self.wb.is_none()
            && self.stores.len() == 0
            && self.fetch_translations.lookups.is_empty()
            && !self.frontend.predicting(at)
            && (synchronizing
                || response_required_to_progress
                    && !self
                        .frontend
                        .has_capacity(self.config.fetch_depth.get(), self.config.fetch_slots()))
        {
            self.sleeping = Some(self.stage_state(at));
            return Ok(());
        }
        match self
            .cycle
            .after_cycles(crate::clock::Tick(at), 1)
            .map(|t| t.0)
        {
            Some(next) => actions.push(SourceAction::WakeAt(next)),
            None => actions.push(SourceAction::Stop("execution tick overflow".into())),
        }
        Ok(())
    }

    fn response(&mut self, at: u64, r: crate::memory::Response, actions: &mut Vec<SourceAction>) {
        if self.finish_walk_request(at, r.id, Some(&r.result), actions) {
            return;
        }
        let (response, target) = riscv::Response::from_memory(&r.result);
        if let Some(stale) = self.frontend.complete(r.id, self.stopped, |pc| {
            riscv::finish_fetch(pc, response).map_err(|f| isa_fault(f, target))
        }) {
            self.timing.discarded_fetches += u64::from(stale);
        } else if let Some(Mem::Synchronizing(expected, _)) = &self.memory {
            assert_eq!(*expected, r.id);
            assert_eq!(r.result, ResponseResult::WriteAck);
            self.timing.instruction_sync_completed += 1;
            let Some(Mem::Synchronizing(_, commit)) = self.memory.take() else {
                unreachable!()
            };
            self.memory = Some(Mem::Ready(ResultSlot::Plain(
                commit,
                None,
                ValueKind::Alu,
                None,
            )));
        } else if let Some(Mem::Waiting(expected, ..)) = &self.memory {
            assert_eq!(*expected, r.id, "unexpected data response ID");
            let Some(Mem::Waiting(_, p, physical, issued_at)) = self.memory.take() else {
                unreachable!()
            };
            let kind = match p.access() {
                Access::Atomic { .. } => ValueKind::Load,
                Access::Read { .. } => {
                    self.metrics
                        .load_completed(at - issued_at, self.cycle.period().0);
                    ValueKind::Load
                }
                Access::Write { .. } => ValueKind::Alu,
            };
            let effect = self.arch.memory_effect(&p, physical, &r.result);
            self.memory = Some(Mem::Ready(match p.complete(response) {
                Ok(c) => match self.exit.take() {
                    Some(code) => ResultSlot::Exit(c, effect, code),
                    None => ResultSlot::Plain(c, effect, kind, None),
                },
                Err(f) => ResultSlot::Fault(isa_fault(f, target)),
            }));
        } else {
            unreachable!("unknown pipeline response")
        }
    }
}
impl CoreModel for FiveStageCore {
    fn report(&self) -> CoreReport<'_> {
        self.arch.report()
    }
}
impl FiveStageCore {
    fn check_drained(&self) -> Result<(), String> {
        if self.stopped
            || self.exit.is_some()
            || self.stores.len() != 0
            || self.stores.inflight.is_some()
            || self.fetch_translations.walking()
            || matches!(
                self.memory,
                Some(Mem::Waiting(..) | Mem::Walk(..) | Mem::Synchronizing(..))
            )
        {
            return Err("pipeline has outstanding memory work".into());
        }
        Ok(())
    }
}

impl crate::memory::CpuSource for FiveStageCore {
    fn checkpoint_ready(&self) -> bool {
        self.check_drained().is_ok()
    }

    fn pause_fetch(&mut self, paused: bool) {
        self.fetch_paused = paused;
    }

    fn save_cpu(&self) -> Result<serde_json::Value, String> {
        self.check_drained()?;
        self.arch.check_checkpoint()?;
        serde_json::to_value(self).map_err(|e| e.to_string())
    }

    fn restore_cpu(&mut self, state: serde_json::Value) -> Result<(), String> {
        let mut saved: Self = serde_json::from_value(state).map_err(|e| e.to_string())?;
        if self.config != saved.config || self.cycle != saved.cycle {
            return Err("pipeline configuration mismatch".into());
        }
        saved.check_drained()?;
        saved.arch.rebind(&mut self.arch, saved.last_event)?;
        saved.access = self.access.clone();
        *self = saved;
        Ok(())
    }

    fn next_interrupt_wake(&self, at: u64) -> Option<InterruptWake> {
        self.arch.next_interrupt_wake(at, self.cycle)
    }
    fn buffered_byte(&self, address: u64) -> Option<u8> {
        self.stores.byte(address, None)
    }
    fn buffered_writes(&self) -> (usize, Option<u64>) {
        (self.stores.len(), self.stores.inflight)
    }

    fn drain_store(&mut self, at: u64) -> Option<SourceAction> {
        if self.arch.instruction_limit || self.stores.inflight.is_some() {
            return None;
        }
        let store = self.stores.front()?.clone();
        self.stores.inflight = Some(self.requests.next_id);
        Some(self.requests.send(
            at,
            PhysicalAddress(store.address),
            Operation::Write { data: store.data },
        ))
    }

    fn take_roi_boundary(&mut self) -> Option<(bool, crate::memory::Counters)> {
        self.roi_boundary.take()
    }
    fn cpu_counters(&self, at: u64) -> Result<crate::memory::Counters, String> {
        let mut timing = self.timing;
        self.stall.charge(&mut timing, at - self.last_event);
        let mut counters = crate::memory::counters(&timing);
        self.arch.extend_counters(at, &mut counters)?;
        if let Some(span) = self.idle_span() {
            let mut metrics = self.metrics.clone();
            metrics.idle(span, (at - self.last_event) / self.cycle.period().0)?;
            counters.extend(metrics.counters());
        } else {
            counters.extend(self.metrics.counters());
        }
        Ok(counters)
    }

    fn defer_exit(&mut self, code: u64) -> bool {
        self.exit = Some(code);
        true
    }
}

impl Source for FiveStageCore {
    fn on_stop(&mut self) {
        self.stopped = true;
        self.sleeping = None;
        self.timing.discarded_fetches += self.frontend.redirect() as u64;
        for (token, _, _) in self.fetch_translations.lookups.drain(..) {
            assert!(self.frontend.discard(token));
            self.timing.discarded_fetches += 1;
        }
    }

    fn on_withdraw(&mut self, at: crate::clock::Tick, id: u64) {
        if self.frontend.discard(id) {
            self.timing.discarded_fetches += 1;
        } else {
            self.finish_walk_request(at.0, id, None, &mut Vec::new());
        }
    }

    fn request_window(&self) -> std::num::NonZeroUsize {
        let sv39 = self.arch.machine.as_ref().and_then(|m| m.sv39_config());
        self.config
            .request_window(sv39)
            .expect("validated CPU request window")
    }
    fn on_event(&mut self, at: u64, event: SourceEvent) -> Vec<SourceAction> {
        let mut actions = Vec::new();
        if let Some(span) = self.idle_span() {
            let period = self.cycle.period().0;
            let skipped = (at - self.last_event).saturating_sub(1) / period;
            if let Err(reason) = self.metrics.idle(span, skipped) {
                return vec![SourceAction::Stop(reason.into())];
            }
            if self.arch.waiting_since.is_some() {
                self.last_event += skipped * period;
            } else if matches!(event, SourceEvent::Response(_)) {
                self.sleeping = None;
                actions.push(SourceAction::WakeAt(at));
            }
        }
        match event {
            SourceEvent::Response(response) if self.stores.inflight == Some(response.id) => {
                if response.result == ResponseResult::WriteAck {
                    let ticks = self.stores.acknowledge(at);
                    self.metrics.store_completed(ticks, self.cycle.period().0);
                } else {
                    let address = self.stores.front().expect("outstanding store").address;
                    actions.push(SourceAction::WriteFailure {
                        id: response.id,
                        address,
                        reason: format!("{:?}", response.result),
                    });
                    self.stopped = true;
                }
            }
            SourceEvent::Response(response) => self.response(at, response, &mut actions),
            SourceEvent::Wake if !self.stopped => {
                let total = match self.metrics.checked_edges(1) {
                    Ok(total) => total,
                    Err(reason) => return vec![SourceAction::Stop(reason.into())],
                };
                let occupancy = self.stores.len();
                self.metrics.advanced = [false; 5];
                self.metrics.flushed = [false; 5];
                let span = self.stage_state(at);
                if span.dependency {
                    self.metrics.add(metrics::Counter::LoadDependencyWait, 1);
                }
                if let Err(fault) = self.edge(at, &mut actions) {
                    actions.push(self.arch.stop_on_fault(fault));
                    self.stopped = true;
                }
                self.metrics.sample(total, span, self.stopped, occupancy);
            }
            SourceEvent::Wake => (),
        }
        if self.arch.take_trap_reservation_clear() {
            actions.insert(0, SourceAction::ClearReservation);
        }
        actions
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::{Fault as TargetFault, Response};
    use std::collections::BTreeMap;

    // Instruction responses arrive one cycle later.
    // D has independent latency, so expectations can be derived edge by edge.
    pub(super) fn drive(
        words: &[u32],
        budget: u64,
        data: ResponseResult,
    ) -> (FiveStageCore, Vec<(u64, u64, Operation)>) {
        drive_with_fetch_latency(words, budget, data, |_| 1)
    }

    pub(super) fn drive_with_fetch_latency(
        words: &[u32],
        budget: u64,
        data: ResponseResult,
        latency: impl Fn(u64) -> u64,
    ) -> (FiveStageCore, Vec<(u64, u64, Operation)>) {
        drive_observed(words, budget, data, latency, |_| {})
    }

    pub(super) fn drive_observed(
        words: &[u32],
        budget: u64,
        data: ResponseResult,
        latency: impl Fn(u64) -> u64,
        observe: impl FnMut(&mut FiveStageCore),
    ) -> (FiveStageCore, Vec<(u64, u64, Operation)>) {
        let experiment = crate::experiment::Experiment::new(crate::experiment::Config {
            tick_femtoseconds: 1000,
            instruction_budget: budget,
        })
        .unwrap();
        let cpu = FiveStageCore::new(
            ArchState::new(0, 256).with_experiment(experiment),
            crate::clock::CpuClock::new(crate::clock::Tick(1)).unwrap(),
        );
        drive_core(cpu, words, data, latency, observe)
    }

    pub(super) fn drive_core(
        mut cpu: FiveStageCore,
        words: &[u32],
        data: ResponseResult,
        latency: impl Fn(u64) -> u64,
        mut observe: impl FnMut(&mut FiveStageCore),
    ) -> (FiveStageCore, Vec<(u64, u64, Operation)>) {
        let mut deliveries = BTreeMap::<u64, Vec<Response>>::new();
        let mut requests = Vec::new();
        for at in 0..4096 {
            for r in deliveries.remove(&at).unwrap_or_default() {
                cpu.on_event(at, SourceEvent::Response(r));
            }
            let actions = cpu.on_event(at, SourceEvent::Wake);
            observe(&mut cpu);
            for action in actions {
                match action {
                    SourceAction::Send {
                        id,
                        address,
                        operation,
                        ..
                    } => {
                        let (delay, result) = match operation {
                            Operation::Fetch { .. } => (
                                latency(address.0),
                                words.get((address.0 / 4) as usize).map_or(
                                    ResponseResult::Fault(TargetFault::Unmapped),
                                    |word| {
                                        ResponseResult::ReadData(word.to_le_bytes().to_vec().into())
                                    },
                                ),
                            ),
                            Operation::Write { .. } => (7, ResponseResult::WriteAck),
                            _ => (7, data.clone()),
                        };
                        requests.push((at, address.0, operation));
                        deliveries.entry(at + delay).or_default().push(Response {
                            source: 0,
                            id,
                            result,
                        });
                    }
                    SourceAction::Stop(_) | SourceAction::Exit(_) => return (cpu, requests),
                    SourceAction::WakeAt(_) => (),
                    SourceAction::ClearReservation => (),
                    SourceAction::WaitForInterrupt => panic!("fixture has no interrupt device"),
                    SourceAction::SynchronizeInstructions { .. }
                    | SourceAction::WriteFailure { .. }
                    | SourceAction::FinishInput
                    | SourceAction::Withdraw { .. }
                    | SourceAction::CancelPending => {
                        panic!("unexpected withdrawal")
                    }
                }
            }
        }
        panic!("missing terminal fault")
    }

    #[test]
    fn older_wb_drains_while_mem_waits_and_load_value_forwards_to_ex() {
        // addi x1,x0,1; ld x3,0(sp); add x4,x3,x1; illegal; sd x3,0(sp)
        let (cpu, requests) = drive(
            &[0x00100093, 0x00013183, 0x00118233, 0, 0x00313023],
            u64::MAX,
            ResponseResult::ReadData(41u64.to_le_bytes().to_vec().into()),
        );
        let data_at = requests
            .iter()
            .find(|(_, _, op)| matches!(op, Operation::Read { .. }))
            .unwrap()
            .0;
        assert_eq!(data_at, 4);
        assert_eq!(
            cpu.arch
                .commits
                .iter()
                .map(|c| (c.at, c.pc, c.writeback.map(|w| (w.register, w.value))))
                .collect::<Vec<_>>(),
            [
                (5, 0, Some((1, 1))),
                (12, 4, Some((3, 41))),
                (13, 8, Some((4, 42)))
            ]
        );
        assert_eq!(cpu.arch.registers[4], 42);
        assert!(
            requests
                .iter()
                .any(|(at, _, op)| *at == data_at && matches!(op, Operation::Fetch { .. }))
        );
        assert!(
            !requests
                .iter()
                .any(|(_, _, op)| matches!(op, Operation::Write { .. }))
        );
        assert_eq!(cpu.arch.fault.as_ref().unwrap().pc, 12);
    }

    #[test]
    fn load_value_forwards_to_store_data_before_load_writeback() {
        let (cpu, requests) = drive(
            &[0x00013183, 0x00313023, 0],
            u64::MAX,
            ResponseResult::ReadData(41u64.to_le_bytes().to_vec().into()),
        );
        assert!(requests.iter().any(|(at, address, op)| *at == 10
            && *address == 256
            && *op
                == Operation::Write {
                    data: 41u64.to_le_bytes().to_vec()
                }));
        assert_eq!(
            cpu.arch.commits.iter().map(|c| c.at).collect::<Vec<_>>(),
            [11, 18]
        );
        let counters = cpu.cpu_counters(19).unwrap();
        assert_eq!(counters["load_use_stall_ticks"], 7);
        assert_eq!(counters["data_stall_ticks"], 7);
    }

    #[test]
    fn taken_branch_redirects_in_ex_after_sequential_prediction() {
        let (cpu, requests) = drive(
            &[0x00000463, 0x00100093, 0],
            u64::MAX,
            ResponseResult::WriteAck,
        );
        let fetches: Vec<_> = requests
            .iter()
            .filter(|(_, _, op)| matches!(op, Operation::Fetch { .. }))
            .map(|(at, addr, _)| (*at, *addr))
            .collect();
        assert_eq!(&fetches[..4], &[(0, 0), (1, 4), (2, 8), (3, 8)]);
        assert_eq!(cpu.arch.commits[0].at, 5);
        let counters = cpu.cpu_counters(8).unwrap();
        assert_eq!(counters["branches"], 1);
        assert_eq!(counters["redirects"], 1);
        assert_eq!(counters["discarded_fetches"], 2);
        assert_eq!(counters["fetch_stall_ticks"], 1);
    }

    #[test]
    fn stopped_source_counts_same_generation_fetch_discard() {
        let experiment = crate::experiment::Experiment::new(crate::experiment::Config {
            tick_femtoseconds: 1000,
            instruction_budget: 1,
        })
        .unwrap();
        let mut cpu = FiveStageCore::new(
            ArchState::new(0, 256).with_experiment(experiment),
            crate::clock::CpuClock::new(crate::clock::Tick(1)).unwrap(),
        );
        cpu.on_event(0, SourceEvent::Wake);
        cpu.on_event(
            1,
            SourceEvent::Response(Response {
                source: 0,
                id: 0,
                result: ResponseResult::ReadData(0x13u32.to_le_bytes().to_vec().into()),
            }),
        );
        for at in 1..=5 {
            cpu.on_event(at, SourceEvent::Wake);
        }
        let before = cpu.cpu_counters(5).unwrap()["discarded_fetches"];
        cpu.on_event(
            6,
            SourceEvent::Response(Response {
                source: 0,
                id: 1,
                result: ResponseResult::Fault(TargetFault::Unmapped),
            }),
        );
        assert_eq!(
            cpu.cpu_counters(6).unwrap()["discarded_fetches"],
            before + 1
        );
        assert_eq!(cpu.arch.committed, 1);
        assert!(cpu.arch.fault.as_ref().is_none());
    }

    #[test]
    fn stale_fetch_fault_after_redirect_is_consumed_before_refetch() {
        // jal x0,0 keeps returning to the only mapped instruction.
        let mut cpu = FiveStageCore::new(
            ArchState::new(0, 256),
            crate::clock::CpuClock::new(crate::clock::Tick(1)).unwrap(),
        );
        let wake = |cpu: &mut FiveStageCore, at| cpu.on_event(at, SourceEvent::Wake);
        let respond = |cpu: &mut FiveStageCore, at, id, result| {
            cpu.on_event(
                at,
                SourceEvent::Response(Response {
                    source: 0,
                    id,
                    result,
                }),
            );
        };
        wake(&mut cpu, 0);
        respond(
            &mut cpu,
            1,
            0,
            ResponseResult::ReadData(0x6fu32.to_le_bytes().to_vec().into()),
        );
        wake(&mut cpu, 1);
        for at in 2..8 {
            assert!(
                wake(&mut cpu, at)
                    .iter()
                    .all(|a| matches!(a, SourceAction::WakeAt(_)))
            );
        }
        assert_eq!(cpu.arch.committed, 1);
        respond(&mut cpu, 8, 1, ResponseResult::Fault(TargetFault::Unmapped));
        assert!(wake(&mut cpu, 8).iter().any(|a| matches!(
            a,
            SourceAction::Send {
                id: 2,
                address: PhysicalAddress(0),
                ..
            }
        )));
        assert!(cpu.arch.fault.as_ref().is_none());
    }

    #[test]
    fn neither_exit_nor_instruction_limit_allows_a_younger_store() {
        let store = 0x00313023;
        let (exit, requests) = drive(
            &[crate::m5::Operation::Exit.instruction(), store],
            u64::MAX,
            ResponseResult::WriteAck,
        );
        assert_eq!(
            exit.arch.experiment.as_ref().unwrap().exit().unwrap().code,
            0
        );
        assert_eq!(exit.arch.committed, 1);
        assert!(
            requests
                .iter()
                .all(|(_, _, op)| matches!(op, Operation::Fetch { .. }))
        );

        let (limited, requests) = drive(&[0x13, store], 1, ResponseResult::WriteAck);
        assert!(limited.arch.instruction_limit);
        assert_eq!(limited.arch.committed, 1);
        assert!(
            requests
                .iter()
                .all(|(_, _, op)| matches!(op, Operation::Fetch { .. }))
        );
    }

    #[test]
    fn data_fault_prevents_younger_store_issue() {
        let (cpu, requests) = drive(
            &[0x00013183, 0x00313023],
            u64::MAX,
            ResponseResult::Fault(TargetFault::Unmapped),
        );
        assert_eq!(cpu.arch.fault.as_ref().unwrap().pc, 0);
        assert_eq!(cpu.arch.committed, 0);
        assert!(
            !requests
                .iter()
                .any(|(_, _, op)| matches!(op, Operation::Write { .. }))
        );
    }
}

#[cfg(test)]
#[path = "pipeline/performance_tests.rs"]
mod performance_tests;
