//! Each wake advances the five latches once, oldest instruction first.
use super::*;
use crate::observation::MemoryEffect;
use riscv::{Class, Decoded};

mod frontend;
mod metrics;
mod stages;
mod translation;
pub(crate) use super::predictor::DirectionPredictorKind;
#[cfg(test)]
use super::predictor::PredictionContext;
use super::predictor::{Prediction, Predictor};
use super::stores;
use frontend::{Fetch, Frontend};
use stages::{Execute, StageSnapshot, Stages};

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

#[derive(Clone, Copy)]
struct BranchOperandSnapshot {
    pending_execute: Option<usize>,
    pending_load: Option<usize>,
    memory: Option<Producer>,
}

struct BranchInputs<'a> {
    operands: BranchOperandSnapshot,
    registers: &'a [u64; 32],
    mem_load_bypass: bool,
    execute_blocks: bool,
    execute_destination: Option<usize>,
    memory_completion: Option<Producer>,
    memory_blocks: bool,
    wb_blocks: bool,
}

#[derive(Clone, Copy)]
struct BranchStageInputs<'a> {
    execute: Option<&'a Execute>,
    memory: Option<&'a Mem>,
    wb: Option<&'a ResultSlot>,
}

#[derive(Clone, Copy)]
struct BranchContext {
    operands: BranchOperandSnapshot,
    memory_completion: Option<Producer>,
}

struct FrontendBranchBypass<'a> {
    fetch: &'a Fetch,
    stage: BranchStageInputs<'a>,
    context: BranchContext,
}

fn branch_operand(rd: usize, inputs: &BranchInputs<'_>) -> Option<u64> {
    if rd == 0 {
        return Some(0);
    }
    if inputs.operands.pending_execute == Some(rd) || inputs.execute_destination == Some(rd) {
        return None;
    }
    if let Some(producer) = inputs
        .memory_completion
        .filter(|producer| producer.rd == rd)
    {
        return (producer.kind != ValueKind::Load || inputs.mem_load_bypass)
            .then_some(producer.value);
    }
    if inputs.operands.pending_load == Some(rd) {
        return None;
    }
    if let Some(producer) = inputs.operands.memory.filter(|producer| producer.rd == rd) {
        return (producer.kind != ValueKind::Load || inputs.mem_load_bypass)
            .then_some(producer.value);
    }
    Some(inputs.registers[rd])
}

fn branch_operands(instruction: &Decoded, inputs: &BranchInputs<'_>) -> Option<[u64; 2]> {
    let mut values = [0; 2];
    for (index, source) in instruction.sources.iter().enumerate() {
        if let Some(rd) = source.filter(|rd| *rd != 0) {
            values[index] = branch_operand(rd, inputs)?;
        }
    }
    Some(values)
}

fn decode_branch_resolution(
    pc: u64,
    prediction: Prediction,
    word: u32,
    inputs: &BranchInputs<'_>,
) -> Option<(u64, u64)> {
    if inputs.execute_blocks || inputs.memory_blocks || inputs.wb_blocks {
        return None;
    }
    let instruction = Decoded::new(word);
    if instruction.class != Class::Branch {
        return None;
    }
    let operands = branch_operands(&instruction, inputs)?;
    let Ok(riscv::Step::Commit(commit)) = instruction.execute(pc, operands) else {
        return None;
    };
    if prediction.next == commit.next_pc {
        return None;
    }
    Some((pc, commit.next_pc))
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

struct ExecuteContext<'a> {
    forwarding: &'a Forwarding,
    wb: Option<&'a ResultSlot>,
    decode: &'a mut Option<Fetch>,
    execute: &'a mut Option<Execute>,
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
    stores: usize,
    execution_serialized: bool,
    store_full: bool,
    store_order_wait: bool,
    load_ready_blocked: bool,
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
    stages: Stages,
    early_branch: Option<(u64, u64, u64)>,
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
            stages: Stages::default(),
            early_branch: None,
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

    fn resolve_prediction(
        &mut self,
        at: u64,
        predicted: u64,
        pc: u64,
        decode: &mut Option<Fetch>,
        execute: &mut Option<Execute>,
        wb_present: bool,
    ) {
        if predicted == pc {
            return;
        }
        let wrong_path = self.frontend.requests_on_path()
            + u64::from(
                decode
                    .as_ref()
                    .is_some_and(|(pc, _, _)| pc.is_multiple_of(4)),
            );
        self.record_prediction_redirect(at, wrong_path, wb_present);
        self.flush_to(decode, execute, pc);
    }

    fn record_prediction_redirect(&mut self, at: u64, wrong_path: u64, wb_present: bool) {
        self.metrics
            .redirect(at, self.arch.committed + u64::from(wb_present) + 2);
        self.metrics
            .add(metrics::Counter::WrongPathFetches, wrong_path);
        self.recovering = true;
        self.timing.redirects += 1;
    }

    fn redirect_frontend(&mut self, pc: u64) {
        self.metrics.flushed[0] |= self.frontend.buffered();
        self.timing.discarded_fetches += self.frontend.redirect() as u64;
        self.fetch_pc = pc;
    }

    fn branch_operand_snapshot(
        execute: Option<&Execute>,
        memory: Option<&Mem>,
    ) -> BranchOperandSnapshot {
        let pending_execute = execute.and_then(|(_, _, instruction)| {
            instruction.as_ref().ok().and_then(Decoded::destination)
        });
        let (pending_load, memory) = match memory {
            Some(Mem::Ready(ResultSlot::Plain(commit, _, kind, _))) => (
                None,
                commit.register_write.map(|(rd, value)| Producer {
                    rd,
                    value,
                    kind: *kind,
                }),
            ),
            Some(Mem::Ready(ResultSlot::Privileged(prepared))) => (
                None,
                prepared.commit.register_write.map(|(rd, value)| Producer {
                    rd,
                    value,
                    kind: ValueKind::Alu,
                }),
            ),
            Some(
                Mem::Waiting(_, pending, ..)
                | Mem::Lookup(pending, ..)
                | Mem::Deferred(pending, ..)
                | Mem::Walk(_, _, pending)
                | Mem::StoreLookup(StoreLookup { pending, .. }),
            ) => (pending.load_destination(), None),
            _ => (None, None),
        };
        BranchOperandSnapshot {
            pending_execute,
            pending_load,
            memory,
        }
    }

    fn branch_inputs(
        &self,
        stage: BranchStageInputs<'_>,
        operands: BranchOperandSnapshot,
        memory_completion: Option<Producer>,
    ) -> BranchInputs<'_> {
        let (execute_blocks, execute_destination) = match stage.execute {
            Some((_, _, Ok(decoded))) => (
                decoded.class.control()
                    || (self.arch.experiment.is_some()
                        && crate::m5::Operation::decode(decoded.word).is_some()),
                decoded.destination(),
            ),
            Some((_, _, Err(_))) => (true, None),
            None => (false, None),
        };
        BranchInputs {
            operands,
            registers: &self.arch.registers,
            mem_load_bypass: self.config.mem_load_bypass,
            execute_blocks,
            execute_destination,
            memory_completion,
            memory_blocks: matches!(
                stage.memory,
                Some(
                    Mem::Ready(
                        ResultSlot::Fault(_) | ResultSlot::Exit(..) | ResultSlot::Service(..)
                    ) | Mem::Synchronizing(..)
                )
            ) || matches!(
                stage.memory,
                Some(Mem::Ready(ResultSlot::Privileged(p))) if p.effect.refetch()
            ),
            wb_blocks: matches!(
                stage.wb,
                Some(ResultSlot::Fault(_) | ResultSlot::Exit(..) | ResultSlot::Service(..))
            ) || matches!(
                stage.wb,
                Some(ResultSlot::Privileged(p))
                    if p.effect.refetch() || p.commit.instruction == riscv::WFI_WORD
            ),
        }
    }

    fn resolve_branch(
        &mut self,
        decode: &Fetch,
        stage: BranchStageInputs<'_>,
        context: BranchContext,
    ) {
        if self.early_branch.is_some() {
            return;
        }
        let (pc, prediction, word) = decode;
        let Ok(word) = word else {
            return;
        };
        let (pc, prediction, word) = (*pc, *prediction, *word);
        let resolution = {
            let inputs = self.branch_inputs(stage, context.operands, context.memory_completion);
            decode_branch_resolution(pc, prediction, word, &inputs)
        };
        let Some((pc, target)) = resolution else {
            return;
        };
        let resolution = (pc, target, self.frontend.requests_on_path());
        self.early_branch = Some(resolution);
        self.redirect_frontend(resolution.1);
    }

    fn resolve_frontend_branch_bypass(&mut self, bypass: FrontendBranchBypass<'_>) {
        self.resolve_branch(bypass.fetch, bypass.stage, bypass.context);
    }

    fn flush_for_trap(&mut self, decode: &mut Option<Fetch>, execute: &mut Option<Execute>) {
        self.recovering = false;
        self.metrics.cancel_recoveries();
        self.predictor.rollback_history();
        self.flush_to(decode, execute, self.arch.pc);
    }

    fn flush_to(&mut self, decode: &mut Option<Fetch>, execute: &mut Option<Execute>, pc: u64) {
        let decoded = decode.take().is_some();
        let executing = execute.take().is_some();
        self.execute_ready = None;
        self.metrics.flushed[0] |= self.frontend.buffered();
        self.metrics.flushed[1] |= decoded;
        self.metrics.flushed[2] |= executing;
        self.timing.discarded_fetches +=
            u64::from(decoded) + u64::from(executing) + self.frontend.redirect() as u64;
        self.early_branch = None;
        self.fetch_pc = pc;
    }

    #[cfg(test)]
    fn flush_pipeline(&mut self, pc: u64) {
        let mut decode = self.stages.decode.current_mut().take();
        let mut execute = self.stages.execute.current_mut().take();
        self.flush_to(&mut decode, &mut execute, pc);
        *self.stages.decode.current_mut() = decode;
        *self.stages.execute.current_mut() = execute;
    }

    fn writeback(
        &mut self,
        at: u64,
        slot: ResultSlot,
        forwarding: &mut Forwarding,
        decode: &mut Option<Fetch>,
        execute: &mut Option<Execute>,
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
                    self.flush_to(decode, execute, commit.next_pc);
                }
                (commit, None, None, None, ValueKind::Alu)
            }
            ResultSlot::Fault(fault) => {
                if self.arch.handle_fault(&fault)? {
                    self.metrics.flushed[4] = true;
                    self.flush_for_trap(decode, execute);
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
        instruction: Execute,
        context: ExecuteContext<'_>,
        actions: &mut Vec<SourceAction>,
    ) -> Mem {
        let ExecuteContext {
            forwarding,
            wb,
            decode,
            execute,
        } = context;
        let (pc, prediction, word) = instruction;
        self.recovering = false;
        let instruction = match word {
            Ok(instruction) => instruction,
            Err(fault) => return Mem::Ready(ResultSlot::Fault(fault)),
        };
        if self.arch.experiment.is_some()
            && let Some(service) = crate::m5::Operation::decode(instruction.word)
        {
            self.resolve_prediction(
                at,
                prediction.next,
                pc.wrapping_add(4),
                decode,
                execute,
                wb.is_some(),
            );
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
                        self.resolve_prediction(
                            at,
                            prediction.next,
                            prepared.commit.next_pc,
                            decode,
                            execute,
                            wb.is_some(),
                        );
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
                    self.flush_to(decode, execute, commit.next_pc);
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
                if let Some((resolved_pc, target, wrong_path)) = self.early_branch
                    && resolved_pc == pc
                {
                    self.early_branch = None;
                    if target != commit.next_pc {
                        let current = self.frontend.requests_on_path()
                            + u64::from(
                                decode
                                    .as_ref()
                                    .is_some_and(|(pc, _, _)| pc.is_multiple_of(4)),
                            );
                        self.record_prediction_redirect(
                            at,
                            wrong_path.saturating_add(current),
                            wb.is_some(),
                        );
                        self.flush_to(decode, execute, commit.next_pc);
                    } else if prediction.next != commit.next_pc {
                        self.record_prediction_redirect(at, wrong_path, wb.is_some());
                    }
                } else {
                    self.resolve_prediction(
                        at,
                        prediction.next,
                        commit.next_pc,
                        decode,
                        execute,
                        wb.is_some(),
                    );
                }
                Mem::Ready(ResultSlot::Plain(commit, None, ValueKind::Alu, training))
            }
            Ok(Step::Memory(pending)) => {
                self.resolve_prediction(
                    at,
                    prediction.next,
                    pc.wrapping_add(4),
                    decode,
                    execute,
                    wb.is_some(),
                );
                let Some(ready) = self.arch.lookup_tick(at, self.cycle, pending.location().2)
                else {
                    return Mem::Ready(ResultSlot::Fault(Fault {
                        reason: "data lookup tick overflow".into(),
                        pc: pending.pc(),
                        addr: None,
                        architectural: None,
                    }));
                };
                self.translate_data(at, pending, ready, wb, actions)
            }
            Err(fault) => Mem::Ready(ResultSlot::Fault(isa_fault(fault, None))),
        }
    }

    fn issue_memory(
        &mut self,
        at: u64,
        pending: Pending,
        physical: PhysicalAddress,
        wb: Option<&ResultSlot>,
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
        let retiring = match wb {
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

    fn execute_depends(execute: Option<&Execute>, destination: Option<usize>) -> bool {
        execute
            .and_then(|(_, _, instruction)| instruction.as_ref().ok())
            .is_some_and(|instruction| destination.is_some_and(|rd| instruction.reads(rd)))
    }

    fn blocked_writeback(&self, wb: Option<&ResultSlot>) -> bool {
        match wb {
            Some(ResultSlot::Store(..)) => self.stores.len() >= self.config.store_capacity,
            Some(ResultSlot::Privileged(prepared))
                if prepared.commit.instruction == riscv::WFI_WORD =>
            {
                self.stores.len() != 0
            }
            Some(ResultSlot::Fault(_) | ResultSlot::Exit(..) | ResultSlot::Service(..)) => {
                self.stores.len() != 0
            }
            _ => false,
        }
    }

    fn memory_completion(
        memory: Option<&Mem>,
        wb: Option<&ResultSlot>,
        rd: usize,
    ) -> Option<Producer> {
        if let Some(Mem::Ready(ResultSlot::Plain(commit, _, kind, _))) = memory
            && let Some((register, value)) = commit.register_write
            && register == rd
        {
            return Some(Producer {
                rd,
                value,
                kind: *kind,
            });
        }
        if let Some(ResultSlot::Plain(commit, _, kind, _)) = wb
            && let Some((register, value)) = commit.register_write
            && register == rd
        {
            return Some(Producer {
                rd,
                value,
                kind: *kind,
            });
        }
        None
    }

    fn idle_span(&self) -> Option<IdleSpan> {
        self.sleeping.or_else(|| {
            self.arch
                .waiting_since
                .map(|_| self.stage_state(self.last_event))
        })
    }

    fn stage_state(&self, at: u64) -> IdleSpan {
        let decode = self.stages.decode.current();
        let execute = self.stages.execute.current();
        let memory = self.stages.memory.current();
        let wb = self.stages.wb.current();
        let valid = [
            self.frontend.ready(at) || self.frontend.waiting(at),
            decode.is_some(),
            execute.is_some(),
            memory.is_some(),
            wb.is_some(),
        ];
        let waiting = [
            self.frontend.waiting(at),
            false,
            false,
            matches!(
                memory,
                Some(Mem::Waiting(..) | Mem::Lookup(..) | Mem::Walk(..) | Mem::StoreLookup(_))
            ),
            false,
        ];
        let dependency = match memory {
            Some(Mem::Waiting(_, p, ..) | Mem::StoreLookup(StoreLookup { pending: p, .. })) => {
                Self::execute_depends(execute.as_ref(), p.load_destination())
            }
            _ => false,
        };
        let load_ready_blocked = match memory {
            Some(Mem::Ready(ResultSlot::Plain(commit, _, ValueKind::Load, _))) => commit
                .register_write
                .is_some_and(|(rd, _)| Self::execute_depends(execute.as_ref(), Some(rd))),
            _ => false,
        };
        let execution_serialized = memory.is_none()
            && execute.is_some()
            && matches!(
                wb,
                Some(
                    ResultSlot::Service(..)
                        | ResultSlot::Privileged(_)
                        | ResultSlot::Fault(_)
                        | ResultSlot::Exit(..)
                )
            );
        let store_full = matches!(wb, Some(ResultSlot::Store(..)))
            && self.stores.len() >= self.config.store_capacity;
        let store_order_wait = matches!(
            wb,
            Some(ResultSlot::Fault(_) | ResultSlot::Exit(..) | ResultSlot::Service(..))
        ) && self.stores.len() != 0;
        IdleSpan {
            valid,
            waiting,
            dependency,
            frontend: self
                .frontend
                .occupancy(self.config.fetch_depth.get(), self.config.fetch_slots()),
            front_ready: self.frontend.ready(at),
            commit_slot: if store_full {
                metrics::CommitSlot::StoreFull
            } else if waiting[3] {
                metrics::CommitSlot::DataWait
            } else if matches!(memory, Some(Mem::Synchronizing(..))) {
                metrics::CommitSlot::Synchronizing
            } else if execute.is_none() && decode.is_none() && !self.frontend.ready(at) {
                metrics::CommitSlot::Frontend
            } else {
                metrics::CommitSlot::Pipeline
            },
            stores: self.stores.len(),
            execution_serialized,
            store_full,
            store_order_wait,
            load_ready_blocked,
        }
    }

    fn edge(&mut self, at: u64, actions: &mut Vec<SourceAction>) -> Result<(), Fault> {
        self.stall.charge(&mut self.timing, at - self.last_event);
        self.last_event = at;

        if self.arch.waiting_for_interrupt(at) {
            actions.push(SourceAction::WaitForInterrupt);
            return Ok(());
        }
        let StageSnapshot {
            decode,
            execute,
            memory,
            wb,
        } = self.stages.take_current();
        let mut current_decode = decode;
        let mut current_execute = execute;
        let current_memory = memory;
        let mut current_wb = wb;
        let branch_snapshot =
            Self::branch_operand_snapshot(current_execute.as_ref(), current_memory.as_ref());
        let mut forwarding = Forwarding::default();
        let blocked_wb = self.blocked_writeback(current_wb.as_ref());
        if matches!(current_wb.as_ref(), Some(ResultSlot::Store(..))) {
            self.metrics
                .add(metrics::Counter::StoreFull, u64::from(blocked_wb));
        }
        if matches!(
            current_wb.as_ref(),
            Some(ResultSlot::Fault(_) | ResultSlot::Exit(..) | ResultSlot::Service(..))
        ) {
            self.metrics
                .add(metrics::Counter::StoreOrderWait, u64::from(blocked_wb));
        }
        let mut next_wb = None;
        if blocked_wb {
            next_wb = current_wb.take();
        } else if let Some(slot) = current_wb.take() {
            let stop = match self.writeback(
                at,
                slot,
                &mut forwarding,
                &mut current_decode,
                &mut current_execute,
            ) {
                Ok(stop) => stop,
                Err(fault) => {
                    self.stages.commit(StageSnapshot {
                        decode: current_decode,
                        execute: current_execute,
                        memory: current_memory,
                        wb: None,
                    });
                    return Err(fault);
                }
            };
            if let Some(stop) = stop {
                actions.push(stop);
                self.stopped = true;
                self.stages.commit(StageSnapshot {
                    decode: current_decode,
                    execute: current_execute,
                    memory: current_memory,
                    wb: None,
                });
                return Ok(());
            }
            if self.arch.waiting_since.is_some() {
                self.predictor.rollback_history();
                self.flush_to(&mut current_decode, &mut current_execute, self.arch.pc);
                self.stall = Stall::None;
                actions.push(SourceAction::WaitForInterrupt);
                self.stages.commit(StageSnapshot {
                    decode: current_decode,
                    execute: current_execute,
                    memory: current_memory,
                    wb: None,
                });
                return Ok(());
            }
        }
        if let Some(write) = self.drain_store(at) {
            actions.push(write);
        }
        let mut next_memory = match current_memory {
            Some(Mem::StoreLookup(lookup)) => {
                self.metrics.add(metrics::Counter::StoreLookupWait, 1);
                Some(if at >= lookup.ready {
                    self.finish_store_lookup(at, lookup, actions)
                } else {
                    if matches!(lookup.result, stores::Load::Wait) {
                        self.metrics.add(metrics::Counter::StorePartialWait, 1);
                    }
                    Mem::StoreLookup(lookup)
                })
            }
            Some(Mem::Deferred(p, pa)) => {
                Some(self.issue_memory(at, p, pa, next_wb.as_ref(), actions))
            }
            Some(Mem::Lookup(p, ready)) => {
                Some(self.translate_data(at, p, ready, next_wb.as_ref(), actions))
            }
            other => other,
        };
        if let Some(Mem::Ready(ResultSlot::Plain(commit, _, kind, _))) = &next_memory {
            forwarding.mem = commit.register_write.map(|(rd, value)| Producer {
                rd,
                value,
                kind: *kind,
            });
        }
        if next_wb.is_none() && matches!(next_memory, Some(Mem::Ready(_))) {
            let Some(Mem::Ready(result)) = next_memory.take() else {
                unreachable!()
            };
            self.metrics.advanced[3] = true;
            next_wb = Some(result);
        }
        let memory_completion = branch_snapshot
            .pending_load
            .and_then(|rd| Self::memory_completion(next_memory.as_ref(), next_wb.as_ref(), rd));
        let branch_context = BranchContext {
            operands: branch_snapshot,
            memory_completion,
        };
        let ready_dependency = forwarding.mem.is_some_and(|producer| {
            producer.kind == ValueKind::Load
                && Self::execute_depends(current_execute.as_ref(), Some(producer.rd))
        });
        let load_interlock =
            !self.config.mem_load_bypass && next_memory.is_none() && ready_dependency;
        let (next_decode, next_execute) = if next_memory.is_none() {
            let serialized = matches!(
                next_wb,
                Some(
                    ResultSlot::Service(..)
                        | ResultSlot::Privileged(_)
                        | ResultSlot::Fault(_)
                        | ResultSlot::Exit(..)
                )
            );
            self.metrics.add(
                metrics::Counter::ExecutionSerialized,
                u64::from(serialized && current_execute.is_some()),
            );
            let budget_boundary = next_wb.is_some() && self.arch.budget_reached(1);
            let fence_wait = (self.stores.len() != 0
                || matches!(next_wb, Some(ResultSlot::Store(..))))
                && current_execute
                    .as_ref()
                    .is_some_and(|(_, _, d)| d.as_ref().is_ok_and(|d| d.fence()));
            if !serialized && fence_wait {
                self.metrics.add(metrics::Counter::StoreOrderWait, 1);
            }
            let level = self.arch.interrupt_lines(at);
            let boundary = self.arch.needs_interrupt_boundary(level);
            if boundary && next_wb.is_none() && self.arch.sample_interrupt(level)? {
                self.flush_for_trap(&mut current_decode, &mut current_execute);
            }
            let privilege_wait = next_wb.is_some()
                && self.arch.machine.is_some()
                && current_execute.as_ref().is_some_and(|(_, _, d)| {
                    d.as_ref()
                        .is_ok_and(|d| d.word & 0x7f == 0x73 && d.word != riscv::WFI_WORD)
                });
            let issue = !(load_interlock
                || serialized
                || budget_boundary
                || fence_wait
                || privilege_wait
                || boundary && next_wb.is_some());
            if let Some((pc, _, decoded)) = &current_execute
                && (matches!(&next_wb, Some(ResultSlot::Privileged(p)) if riscv::isa::is_csr(p.commit.instruction))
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
                && let Some((pc, _, Ok(d))) = &current_execute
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
                && let Some(instruction) = current_execute.take()
            {
                self.execute_ready = None;
                self.metrics.advanced[2] = true;
                next_memory = Some(self.execute_stage(
                    at,
                    instruction,
                    ExecuteContext {
                        forwarding: &forwarding,
                        wb: next_wb.as_ref(),
                        decode: &mut current_decode,
                        execute: &mut current_execute,
                    },
                    actions,
                ));
            }
            if let Some(fetch) = current_decode.as_ref() {
                self.resolve_branch(
                    fetch,
                    BranchStageInputs {
                        execute: current_execute.as_ref(),
                        memory: next_memory.as_ref(),
                        wb: next_wb.as_ref(),
                    },
                    branch_context,
                );
            }
            if current_execute.is_none() {
                self.metrics.advanced[1] = current_decode.is_some();
                self.metrics.advanced[0] = self.frontend.ready(at);
                let next_execute = current_decode
                    .take()
                    .map(|(pc, prediction, word)| (pc, prediction, word.map(Decoded::new)));
                let next_decode = self.frontend.pop(at);
                if let Some(fetch) = next_decode.as_ref() {
                    self.resolve_frontend_branch_bypass(FrontendBranchBypass {
                        fetch,
                        stage: BranchStageInputs {
                            execute: next_execute.as_ref(),
                            memory: next_memory.as_ref(),
                            wb: next_wb.as_ref(),
                        },
                        context: branch_context,
                    });
                }
                (next_decode, next_execute)
            } else {
                (current_decode.take(), current_execute.take())
            }
        } else {
            if let Some(fetch) = current_decode.as_ref() {
                self.resolve_branch(
                    fetch,
                    BranchStageInputs {
                        execute: current_execute.as_ref(),
                        memory: next_memory.as_ref(),
                        wb: next_wb.as_ref(),
                    },
                    branch_context,
                );
            }
            (current_decode.take(), current_execute.take())
        };
        let synchronizing = matches!(next_memory, Some(Mem::Synchronizing(..)));
        self.stages.commit(StageSnapshot {
            decode: next_decode,
            execute: next_execute,
            memory: next_memory,
            wb: next_wb,
        });
        self.advance_fetch_lookups(at, actions);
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
        let stage_decode = self.stages.decode.current();
        let stage_execute = self.stages.execute.current();
        let stage_memory = self.stages.memory.current();
        let stage_wb = self.stages.wb.current();
        self.stall = if load_interlock {
            Stall::LoadUse
        } else if let Some(
            Mem::Waiting(_, pending, ..) | Mem::StoreLookup(StoreLookup { pending, .. }),
        ) = stage_memory
        {
            if Self::execute_depends(stage_execute.as_ref(), pending.load_destination()) {
                Stall::LoadUse
            } else {
                Stall::Data
            }
        } else if matches!(stage_memory, Some(Mem::Walk(..) | Mem::Lookup(..))) {
            Stall::Data
        } else if synchronizing {
            Stall::Synchronizing
        } else if self.execute_ready.is_some() {
            Stall::Arithmetic
        } else if self.recovering {
            Stall::Control
        } else if stage_decode.is_none() && self.frontend.waiting(at) {
            Stall::Fetch
        } else {
            Stall::None
        };
        let response_required_to_progress = matches!(stage_memory, Some(Mem::Waiting(..)))
            || (stage_memory.is_none()
                && stage_execute.is_none()
                && stage_decode.is_none()
                && !self.frontend.ready(at)
                && !self.arch.has_interrupt_sources());
        let has_frontend_capacity = self
            .frontend
            .has_capacity(self.config.fetch_depth.get(), self.config.fetch_slots());
        let store_wait = self.blocked_writeback(stage_wb.as_ref())
            && self.stores.inflight().is_some()
            && !has_frontend_capacity
            && !self.frontend.predicting(at)
            && self.fetch_translations.lookups.is_empty()
            && match stage_memory {
                None => {
                    !matches!(stage_wb, Some(ResultSlot::Store(..)))
                        && (stage_execute.is_some()
                            || (stage_execute.is_none()
                                && stage_decode.is_none()
                                && !self.frontend.ready(at)))
                }
                Some(
                    Mem::Waiting(..) | Mem::Walk(..) | Mem::Synchronizing(..) | Mem::Ready(..),
                ) => true,
                _ => false,
            };
        if self.config.suspend_idle
            && self.stores.len() == 0
            && stage_wb.is_none()
            && self.fetch_translations.lookups.is_empty()
            && !self.frontend.predicting(at)
            && (synchronizing || response_required_to_progress && !has_frontend_capacity)
        {
            self.sleeping = Some(self.stage_state(at));
            return Ok(());
        }
        if self.config.suspend_idle && store_wait {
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
        } else {
            let memory = self.stages.memory.current_mut();
            if let Some(Mem::Synchronizing(expected, _)) = memory {
                assert_eq!(*expected, r.id);
                assert_eq!(r.result, ResponseResult::WriteAck);
                self.timing.instruction_sync_completed += 1;
                let Some(Mem::Synchronizing(_, commit)) = memory.take() else {
                    unreachable!()
                };
                *memory = Some(Mem::Ready(ResultSlot::Plain(
                    commit,
                    None,
                    ValueKind::Alu,
                    None,
                )));
            } else if let Some(Mem::Waiting(expected, ..)) = memory {
                assert_eq!(*expected, r.id, "unexpected data response ID");
                let Some(Mem::Waiting(_, p, physical, issued_at)) = memory.take() else {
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
                *memory = Some(Mem::Ready(match p.complete(response) {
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
            || self.stores.inflight().is_some()
            || self.fetch_translations.walking()
            || matches!(
                self.stages.memory.current(),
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
        (self.stores.len(), self.stores.inflight())
    }

    fn drain_store(&mut self, at: u64) -> Option<SourceAction> {
        if self.arch.instruction_limit || self.stores.inflight().is_some() {
            return None;
        }
        let (address, data) = self.stores.issue(self.requests.next_id)?;
        Some(
            self.requests
                .send(at, PhysicalAddress(address), Operation::Write { data }),
        )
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
            SourceEvent::Response(response) if self.stores.inflight() == Some(response.id) => {
                if response.result == ResponseResult::WriteAck {
                    let ticks = self.stores.acknowledge(response.id, at);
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
        self.arch.publish_trap_actions(&mut actions);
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
                    | SourceAction::WithdrawIfPending { .. }
                    | SourceAction::WithdrawAt { .. }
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
    fn taken_branch_starts_fetch_in_id_after_sequential_prediction() {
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
        assert_eq!(&fetches[..4], &[(0, 0), (1, 8), (2, 12), (3, 16)]);
        assert_eq!(cpu.arch.commits[0].at, 5);
        let counters = cpu.cpu_counters(8).unwrap();
        assert_eq!(counters["branches"], 1);
        assert_eq!(counters["redirects"], 1);
        assert_eq!(counters["discarded_fetches"], 0);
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
