use crate::address::{PhysicalAddress, VirtualAddress};
use crate::machine::{Translation, TranslationRequest, Walk};
use crate::memory::{
    CpuSource, InterruptWake, Operation, ResponseResult, Source, SourceAction, SourceEvent,
};
use crate::riscv::{self, Access, Pending, Step};

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RegisterWrite {
    pub register: u64,
    pub value: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Commit {
    pub at: u64,
    pub pc: u64,
    pub instruction: u32,
    pub writeback: Option<RegisterWrite>,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Fault {
    pub reason: String,
    pub pc: u64,
    pub addr: Option<u64>,
    architectural: Option<riscv::Fault>,
}

mod arch;
pub(crate) use arch::ArchState;
mod ooo;
#[cfg(feature = "python")]
pub(crate) use ooo::OOO_BUCKETS;
pub(crate) use ooo::{OutOfOrderConfig, OutOfOrderCore};
mod pipeline;
pub(crate) use pipeline::{FiveStageCore, PipelineConfig};
pub(crate) mod predictor;
pub(crate) use predictor::DirectionPredictorKind;
pub(crate) mod stores;

#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum CpuLifecycle {
    #[default]
    Running,
    Draining,
    Stopped,
}

impl CpuLifecycle {
    fn pause_fetch(&mut self, paused: bool) {
        if !self.stopped() {
            *self = if paused {
                Self::Draining
            } else {
                Self::Running
            };
        }
    }

    fn paused(self) -> bool {
        self != Self::Running
    }

    fn stopped(self) -> bool {
        self == Self::Stopped
    }

    fn stop(&mut self) {
        *self = Self::Stopped;
    }

    fn check_restore(self, cpu: &dyn CpuSource) -> Result<(), String> {
        if self.stopped() || !cpu.checkpoint_ready() {
            return Err("CPU restore requires a drained execution boundary".into());
        }
        Ok(())
    }
}

enum Phase {
    Start,
    WaitingForInterrupt,
    FetchLookup,
    FetchWalk(u64, Walk),
    Fetch(u64),
    Execute(Result<u32, Fault>),
    Data(u64, Pending, PhysicalAddress),
    DataLookup(Pending),
    DataWalk(u64, Walk, Pending),
    Synchronizing(u64, riscv::Commit),
    DrainingWalk(u64, Walk),
    Stopped,
}

#[derive(Default, Clone, Copy, serde::Serialize, serde::Deserialize)]
struct Timing {
    arithmetic_stall_ticks: u64,
    csr_serialization_ticks: u64,
    fetch_stall_ticks: u64,
    data_stall_ticks: u64,
    load_use_stall_ticks: u64,
    control_stall_ticks: u64,
    branches: u64,
    redirects: u64,
    discarded_fetches: u64,
    instruction_syncs: u64,
    instruction_sync_completed: u64,
    instruction_sync_ticks: u64,
}

#[derive(Default, serde::Serialize, serde::Deserialize)]
struct Requests {
    next_id: u64,
}
impl Requests {
    fn allocate(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id = id.wrapping_add(1);
        id
    }

    fn synchronize_instructions(&mut self) -> SourceAction {
        SourceAction::SynchronizeInstructions {
            id: self.allocate(),
        }
    }

    fn send(&mut self, at: u64, address: PhysicalAddress, operation: Operation) -> SourceAction {
        SourceAction::Send {
            at,
            id: self.allocate(),
            address,
            operation,
        }
    }

    fn send_data(&mut self, at: u64, physical: PhysicalAddress, pending: &Pending) -> SourceAction {
        let operation = match pending.access() {
            Access::Atomic {
                kind,
                width,
                operand,
                ..
            } => Operation::Atomic {
                kind: *kind,
                width: *width,
                operand: *operand,
            },
            Access::Read { size, .. } => Operation::Read { size: *size },
            Access::Write { data, .. } => Operation::Write { data: data.clone() },
        };
        self.send(at, physical, operation)
    }
}

pub struct BlockingCore {
    arch: ArchState,
    lifecycle: CpuLifecycle,
    cycle: crate::clock::CpuClock,
    requests: Requests,
    timing: Timing,
    last_event: u64,
    phase: Phase,
    mmio_exit: Option<u64>,
}

/// Architectural observations collected after component execution.
#[derive(Default)]
pub(crate) struct CoreReport<'a> {
    pub commits: &'a [Commit],
    pub committed: u64,
    pub timer_interrupts: u64,
    pub fault: Option<&'a Fault>,
    pub observation_error: Option<&'a str>,
    pub instruction_limit: bool,
    pub exit: Option<crate::experiment::Exit>,
    pub regions: &'a [crate::experiment::Region],
}

pub(crate) trait CoreModel: CpuSource {
    fn report(&self) -> CoreReport<'_>;
}

impl CoreModel for BlockingCore {
    fn report(&self) -> CoreReport<'_> {
        self.arch.report()
    }
}

impl BlockingCore {
    pub fn new(entry: u64, stack_pointer: u64, cycle: crate::clock::CpuClock) -> Self {
        Self::from_arch(ArchState::new(entry, stack_pointer), cycle)
    }

    pub(crate) fn from_arch(arch: ArchState, cycle: crate::clock::CpuClock) -> Self {
        Self {
            arch,
            lifecycle: CpuLifecycle::default(),
            cycle,
            requests: Requests::default(),
            timing: Timing::default(),
            last_event: 0,
            phase: Phase::Start,
            mmio_exit: None,
        }
    }

    pub fn with_machine_mode(mut self, enabled: bool) -> Self {
        self.arch.machine = enabled.then(crate::machine::Machine::default);
        self
    }

    pub fn with_sv39(mut self, config: crate::machine::Sv39Config) -> Self {
        self.arch.machine = Some(crate::machine::Machine::with_sv39(config));
        self
    }

    pub fn with_timer(mut self, timer: crate::timer::Line) -> Self {
        self.arch.timer = Some(timer);
        self
    }

    pub fn timer_interrupts(&self) -> u64 {
        self.arch.timer_interrupts
    }

    pub fn pc(&self) -> u64 {
        self.arch.pc
    }

    pub fn with_experiment(mut self, experiment: crate::experiment::Experiment) -> Self {
        self.arch = self.arch.with_experiment(experiment);
        self
    }

    pub fn experiment(&self) -> Option<&crate::experiment::Experiment> {
        self.arch.experiment.as_ref()
    }

    pub fn instruction_limit(&self) -> bool {
        self.arch.instruction_limit
    }

    pub fn with_observer(mut self, observer: impl crate::observation::Observer + 'static) -> Self {
        self.arch = self.arch.with_observer(observer);
        self
    }

    pub fn observation_error(&self) -> Option<&str> {
        self.arch.observation_error.as_deref()
    }

    pub fn registers(&self) -> &[u64; 32] {
        &self.arch.registers
    }

    pub fn commits(&self) -> &[Commit] {
        &self.arch.commits
    }

    pub fn with_trace(mut self, retain: bool) -> Self {
        self.arch = self.arch.with_trace(retain);
        self
    }
    pub fn committed(&self) -> u64 {
        self.arch.committed
    }

    pub fn fault(&self) -> Option<&Fault> {
        self.arch.fault.as_ref()
    }

    fn fetch(&mut self, at: u64) -> SourceAction {
        if self.lifecycle.paused() {
            self.phase = Phase::Start;
            return match self.cycle.after_cycles(crate::clock::Tick(at), 1) {
                Some(next) => SourceAction::WakeAt(next.0),
                None => SourceAction::Stop("paused fetch tick overflow".into()),
            };
        }
        let Some(ready) = self
            .arch
            .lookup_tick(at, self.cycle, riscv::AccessKind::Fetch)
        else {
            return SourceAction::Stop("fetch lookup tick overflow".into());
        };
        if ready != at {
            self.phase = Phase::FetchLookup;
            return SourceAction::WakeAt(ready);
        }
        let translation = self.arch.fetch_translation(self.arch.pc, at);
        self.translated_fetch(at, translation)
    }

    fn translated_fetch(&mut self, at: u64, translation: Translation) -> SourceAction {
        match translation {
            Translation::Physical(address) => {
                self.phase = Phase::Fetch(self.requests.next_id);
                self.requests
                    .send(at, address, Operation::Fetch { size: 4 })
            }
            Translation::Fault(fault) => self.latch_fetch(at, Err(isa_fault(fault, None))),
            Translation::Walk(walk, address, op) => {
                self.phase = Phase::FetchWalk(self.requests.next_id, walk);
                self.requests.send(at, address, op)
            }
            Translation::Busy | Translation::Stale => unreachable!("single blocking walk"),
        }
    }

    fn translated_data(
        &mut self,
        at: u64,
        pending: Pending,
        translation: Translation,
    ) -> Result<SourceAction, Fault> {
        match translation {
            Translation::Physical(address) => {
                let id = self.requests.next_id;
                let send = self.requests.send_data(at, address, &pending);
                self.phase = Phase::Data(id, pending, address);
                Ok(send)
            }
            Translation::Walk(walk, address, op) => {
                self.phase = Phase::DataWalk(self.requests.next_id, walk, pending);
                Ok(self.requests.send(at, address, op))
            }
            Translation::Fault(fault) => Err(isa_fault(fault, None)),
            Translation::Busy | Translation::Stale => unreachable!("single blocking walk"),
        }
    }

    fn latch_fetch(&mut self, at: u64, instruction: Result<u32, Fault>) -> SourceAction {
        if self.arch.machine.is_none()
            && let Err(fault) = instruction
        {
            self.phase = Phase::Stopped;
            return self.arch.stop_on_fault(fault);
        }
        let Some(next) = self
            .cycle
            .after_cycles(crate::clock::Tick(at), 1)
            .map(|t| t.0)
        else {
            return SourceAction::Stop(format!(
                "execution tick overflow: {at} + {}",
                self.cycle.period()
            ));
        };
        self.phase = Phase::Execute(instruction);
        SourceAction::WakeAt(next)
    }

    fn sample_interrupt(&mut self, at: u64) -> Result<bool, Fault> {
        if self.arch.machine.is_none() {
            return Ok(false);
        }
        let level = self.arch.interrupt_lines(at);
        Ok(self.arch.needs_interrupt_boundary(level) && self.arch.sample_interrupt(level)?)
    }

    fn execute(&mut self, at: u64, instruction: Result<u32, Fault>) -> Result<SourceAction, Fault> {
        if self.sample_interrupt(at)? {
            self.timing.discarded_fetches += 1;
            return Ok(self.fetch(at));
        }
        let instruction = instruction?;
        if self.arch.experiment.is_some()
            && let Some(op) = crate::m5::Operation::decode(instruction)
        {
            let commit = self.arch.service(at, self.arch.pc, op)?;
            return self.commit(at, commit, None, None, Some(op));
        }
        let counters = self.arch.counters(at, self.cycle);
        if let Some(machine) = &mut self.arch.machine
            && let Some(result) =
                machine.prepare(self.arch.pc, instruction, &self.arch.registers, counters)
        {
            let prepared = result.map_err(|fault| isa_fault(fault, None))?;
            let (commit, clock) = prepared.commit(machine, counters);
            return self.commit(at, commit, None, clock, None);
        }
        let decoded = riscv::Decoded::new(instruction);
        match decoded
            .execute(self.arch.pc, decoded.read(&self.arch.registers))
            .map_err(|fault| isa_fault(fault, None))?
        {
            Step::Commit(commit) => {
                if decoded.instruction_fence() {
                    self.phase = Phase::Synchronizing(self.requests.next_id, commit);
                    self.timing.instruction_syncs += 1;
                    return Ok(self.requests.synchronize_instructions());
                }
                if decoded.class.control() {
                    self.timing.branches += 1;
                    self.timing.redirects +=
                        u64::from(commit.next_pc != self.arch.pc.wrapping_add(4));
                }
                self.commit(at, commit, None, None, None)
            }
            Step::Memory(pending) => {
                let Some(ready) = self.arch.lookup_tick(at, self.cycle, pending.location().2)
                else {
                    return Ok(SourceAction::Stop("data lookup tick overflow".into()));
                };
                if ready != at {
                    self.phase = Phase::DataLookup(pending);
                    return Ok(SourceAction::WakeAt(ready));
                }
                let translation = self.arch.data_translation(&pending, at);
                self.translated_data(at, pending, translation)
            }
        }
    }

    fn commit(
        &mut self,
        at: u64,
        commit: riscv::Commit,
        memory: Option<crate::observation::MemoryEffect>,
        clock: Option<crate::machine::ClockSample>,
        service: Option<crate::m5::Operation>,
    ) -> Result<SourceAction, Fault> {
        self.arch
            .retire(at, commit, memory, &self.timing, service, clock)?;
        if let Some(stop) = self.arch.retirement_stop(self.mmio_exit.take()) {
            return Ok(stop);
        }
        if self.arch.waiting_since.is_some() {
            self.phase = Phase::WaitingForInterrupt;
            return Ok(SourceAction::WaitForInterrupt);
        }
        self.sample_interrupt(at)?;
        Ok(self.fetch(at))
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
enum ResumePhase {
    Start,
    Execute(u32),
    WaitingForInterrupt,
}

impl Phase {
    fn resume_phase(&self) -> Option<ResumePhase> {
        match self {
            Self::Start => Some(ResumePhase::Start),
            Self::Execute(Ok(word)) => Some(ResumePhase::Execute(*word)),
            Self::WaitingForInterrupt => Some(ResumePhase::WaitingForInterrupt),
            _ => None,
        }
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
struct BlockingState<A> {
    arch: A,
    cycle: crate::clock::CpuClock,
    phase: ResumePhase,
    timing: Timing,
    last_event: u64,
    next_id: u64,
}

impl CpuSource for BlockingCore {
    fn pause_fetch(&mut self, paused: bool) {
        self.lifecycle.pause_fetch(paused);
    }

    fn defer_exit(&mut self, code: u64) -> bool {
        self.mmio_exit = Some(code);
        true
    }

    fn checkpoint_ready(&self) -> bool {
        self.phase.resume_phase().is_some()
    }

    fn save_cpu(&self) -> Result<serde_json::Value, String> {
        let phase = self
            .phase
            .resume_phase()
            .ok_or("CPU is not at an execution boundary")?;
        self.arch.check_checkpoint()?;
        serde_json::to_value(BlockingState {
            arch: &self.arch,
            cycle: self.cycle,
            phase,
            timing: self.timing,
            last_event: self.last_event,
            next_id: self.requests.next_id,
        })
        .map_err(|e| e.to_string())
    }

    fn restore_cpu(&mut self, state: serde_json::Value) -> Result<(), String> {
        self.lifecycle.check_restore(self)?;
        let mut state: BlockingState<ArchState> =
            serde_json::from_value(state).map_err(|e| e.to_string())?;
        if state.cycle != self.cycle {
            return Err("blocking CPU clock mismatch".into());
        }
        let phase = match (state.phase, state.arch.waiting_since) {
            (ResumePhase::Start, None) => Phase::Start,
            (ResumePhase::Execute(word), None) => Phase::Execute(Ok(word)),
            (ResumePhase::WaitingForInterrupt, Some(_)) => Phase::WaitingForInterrupt,
            _ => return Err("invalid interrupt wait state".into()),
        };
        state.arch.rebind(&mut self.arch, state.last_event)?;
        self.arch = state.arch;
        self.phase = phase;
        self.timing = state.timing;
        self.last_event = state.last_event;
        self.requests.next_id = state.next_id;
        Ok(())
    }

    fn next_interrupt_wake(&self, at: u64) -> Option<InterruptWake> {
        self.arch.next_interrupt_wake(at, self.cycle)
    }
    fn take_roi_boundary(&mut self) -> Option<(bool, crate::memory::Counters)> {
        self.arch.roi_boundary.take()
    }
    fn cpu_counters(&self, at: u64) -> Result<crate::memory::Counters, String> {
        let mut timing = self.timing;
        match self.phase {
            Phase::Fetch(_) | Phase::FetchLookup | Phase::FetchWalk(..) => {
                timing.fetch_stall_ticks += at - self.last_event
            }
            Phase::Data(..) | Phase::DataLookup(_) | Phase::DataWalk(..) => {
                timing.data_stall_ticks += at - self.last_event
            }
            Phase::Synchronizing(..) => timing.instruction_sync_ticks += at - self.last_event,
            _ => (),
        }
        let mut counters = crate::memory::counters(&timing);
        self.arch.extend_counters(at, &mut counters)?;
        Ok(counters)
    }
}

impl Source for BlockingCore {
    fn on_stop(&mut self) {
        self.lifecycle.stop();
        let phase = std::mem::replace(&mut self.phase, Phase::Stopped);
        self.timing.discarded_fetches +=
            u64::from(matches!(phase, Phase::Fetch(_) | Phase::FetchWalk(..)));
        if let Phase::FetchWalk(id, walk)
        | Phase::DataWalk(id, walk, _)
        | Phase::DrainingWalk(id, walk) = phase
        {
            self.phase = Phase::DrainingWalk(id, walk);
        }
    }

    fn on_withdraw(&mut self, at: crate::clock::Tick, id: u64) {
        if matches!(self.phase, Phase::DrainingWalk(expected, _) if expected == id) {
            let Phase::DrainingWalk(_, walk) = std::mem::replace(&mut self.phase, Phase::Stopped)
            else {
                unreachable!()
            };
            self.arch
                .machine
                .as_mut()
                .unwrap()
                .cancel_walk(walk, None, at.0);
        }
    }

    fn on_event(&mut self, at: u64, event: SourceEvent) -> Vec<SourceAction> {
        let elapsed = at - self.last_event;
        self.last_event = at;
        match self.phase {
            Phase::Fetch(_) | Phase::FetchLookup | Phase::FetchWalk(..) => {
                self.timing.fetch_stall_ticks += elapsed
            }
            Phase::Data(..) | Phase::DataLookup(_) | Phase::DataWalk(..) => {
                self.timing.data_stall_ticks += elapsed
            }
            Phase::Synchronizing(..) => self.timing.instruction_sync_ticks += elapsed,
            _ => (),
        }
        let phase = std::mem::replace(&mut self.phase, Phase::Stopped);
        let action = match (phase, event) {
            (Phase::Start, SourceEvent::Wake) => Ok(self.fetch(at)),
            (Phase::DrainingWalk(id, walk), SourceEvent::Response(r)) if id == r.id => {
                self.arch
                    .machine
                    .as_mut()
                    .unwrap()
                    .cancel_walk(walk, Some(&r.result), at);
                return Vec::new();
            }
            (Phase::WaitingForInterrupt, SourceEvent::Wake) => {
                if self.arch.waiting_for_interrupt(at) {
                    self.phase = Phase::WaitingForInterrupt;
                    Ok(SourceAction::WaitForInterrupt)
                } else {
                    self.sample_interrupt(at).map(|_| self.fetch(at))
                }
            }
            (Phase::FetchLookup, SourceEvent::Wake) => {
                let translation = self.arch.fetch_translation(self.arch.pc, at);
                Ok(self.translated_fetch(at, translation))
            }
            (Phase::DataLookup(p), SourceEvent::Wake) => {
                let translation = self.arch.data_translation(&p, at);
                self.translated_data(at, p, translation)
            }
            (Phase::FetchWalk(id, walk), SourceEvent::Response(r)) if id == r.id => {
                let translation = self
                    .arch
                    .machine
                    .as_mut()
                    .unwrap()
                    .resume_walk(walk, &r.result, at);
                Ok(self.translated_fetch(at, translation))
            }
            (Phase::DataWalk(id, walk, p), SourceEvent::Response(r)) if id == r.id => {
                let translation = self
                    .arch
                    .machine
                    .as_mut()
                    .unwrap()
                    .resume_walk(walk, &r.result, at);
                self.translated_data(at, p, translation)
            }
            (Phase::Execute(instruction), SourceEvent::Wake) => self.execute(at, instruction),
            (Phase::Fetch(id), SourceEvent::Response(response)) if id == response.id => {
                let (response, target_fault) = riscv::Response::from_memory(&response.result);
                let instruction = riscv::finish_fetch(self.arch.pc, response)
                    .map_err(|fault| isa_fault(fault, target_fault));
                Ok(self.latch_fetch(at, instruction))
            }
            (Phase::Data(id, pending, physical), SourceEvent::Response(response))
                if id == response.id =>
            {
                let memory = self
                    .arch
                    .memory_effect(&pending, physical, &response.result);
                let (response, target_fault) = riscv::Response::from_memory(&response.result);
                pending
                    .complete(response)
                    .map_err(|fault| isa_fault(fault, target_fault))
                    .and_then(|commit| self.commit(at, commit, memory, None, None))
            }
            (Phase::Synchronizing(id, commit), SourceEvent::Response(response))
                if id == response.id =>
            {
                assert_eq!(response.result, ResponseResult::WriteAck);
                self.timing.instruction_sync_completed += 1;
                self.commit(at, commit, None, None, None)
            }
            (phase, _) => {
                self.phase = phase;
                return Vec::new();
            }
        };
        let mut actions = vec![match action {
            Ok(action) => action,
            Err(fault) => match self.arch.handle_fault(&fault) {
                Ok(true) => self.fetch(at),
                Ok(false) => self.arch.stop_on_fault(fault),
                Err(error) => self.arch.stop_on_fault(error),
            },
        }];
        self.arch.publish_trap_actions(&mut actions);
        actions
    }
}

fn isa_fault(fault: riscv::Fault, target: Option<crate::memory::Fault>) -> Fault {
    let reason = match target {
        Some(target) => format!("{:?}: {target:?}", fault.reason),
        None => format!("{:?}", fault.reason),
    };
    Fault {
        reason,
        pc: fault.pc,
        addr: fault.address,
        architectural: Some(fault),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::{Route, RunLimits, RunResult, StopReason, System, Target};

    const LD: u32 = 0x0001_3183; // ld x3, 0(x2)
    const ADDI: u32 = 0x0011_8013; // addi x0, x3, 1
    const SD: u32 = 0x0430_3023; // sd x3, 64(x0)

    #[test]
    fn restore_cannot_discard_inflight_fetch() {
        let cycle = crate::clock::CpuClock::new(crate::clock::Tick(1)).unwrap();
        let mut blocking = BlockingCore::new(0, 64, cycle);
        let mut ooo =
            OutOfOrderCore::configured(ArchState::new(0, 64), cycle, OutOfOrderConfig::minimal());
        for cpu in [&mut blocking as &mut dyn CoreModel, &mut ooo] {
            let snapshot = cpu.save_cpu().unwrap();
            assert!(
                cpu.on_event(0, SourceEvent::Wake)
                    .iter()
                    .any(|event| matches!(event, SourceAction::Send { .. }))
            );
            assert!(cpu.restore_cpu(snapshot).is_err());
            assert!(!cpu.checkpoint_ready());
        }
    }

    #[test]
    fn blocking_drain_finishes_the_latched_instruction_and_defers_the_next_fetch() {
        let cycle = crate::clock::CpuClock::new(crate::clock::Tick(3)).unwrap();
        let mut cpu = BlockingCore::new(0, 64, cycle);
        cpu.phase = Phase::Execute(Ok(ADDI));
        cpu.pause_fetch(true);
        for at in [3, 6] {
            assert_eq!(
                cpu.on_event(at, SourceEvent::Wake),
                [SourceAction::WakeAt(at + 3)]
            );
            assert_eq!(cpu.committed(), 1);
            assert_eq!(cpu.pc(), 4);
        }
        let mut restored = BlockingCore::new(0, 64, cycle);
        restored.restore_cpu(cpu.save_cpu().unwrap()).unwrap();
        cpu.pause_fetch(false);
        let actions = cpu.on_event(9, SourceEvent::Wake);
        assert_eq!(actions, restored.on_event(9, SourceEvent::Wake));
        assert!(matches!(
            actions.as_slice(),
            [SourceAction::Send {
                at: 9,
                id: 0,
                address: PhysicalAddress(4),
                operation: Operation::Fetch { .. }
            }]
        ));
    }

    #[test]
    fn rejected_restore_preserves_the_latched_instruction_and_architecture() {
        use crate::clock::{CpuClock, Tick};
        use crate::memory::Response;

        let ready = |period| {
            let mut cpu = BlockingCore::new(0, 64, CpuClock::new(Tick(period)).unwrap())
                .with_machine_mode(true);
            let actions = cpu.on_event(0, SourceEvent::Wake);
            let [SourceAction::Send { id, .. }] = actions.as_slice() else {
                panic!("{actions:?}")
            };
            let fetch = Response {
                source: 0,
                id: *id,
                result: ResponseResult::ReadData(0x02a0_0193u32.to_le_bytes().into()),
            };
            assert_eq!(
                cpu.on_event(1, SourceEvent::Response(fetch)),
                [SourceAction::WakeAt(1 + period)]
            );
            cpu
        };
        let mut cpu = ready(2);
        cpu.arch.machine_external = Some(Default::default());
        let before = cpu.save_cpu().unwrap();
        let mut invalid = before.clone();
        invalid["arch"]["pc"] = 32.into();
        invalid["arch"]["waiting_since"] = 1.into();
        assert!(cpu.restore_cpu(invalid).is_err());
        assert_eq!(cpu.pc(), 0);
        assert_eq!(cpu.save_cpu().unwrap(), before);
        let mut future = before.clone();
        future["phase"] = "WaitingForInterrupt".into();
        future["arch"]["waiting_since"] = 2.into();
        assert!(cpu.restore_cpu(future).is_err());
        let mut waiting = before.clone();
        waiting["phase"] = "WaitingForInterrupt".into();
        waiting["arch"]["waiting_since"] = 1.into();
        let mut no_source = ready(2);
        assert!(no_source.restore_cpu(waiting.clone()).is_err());
        no_source.arch.machine_external = Some(Default::default());
        no_source.restore_cpu(waiting).unwrap();
        assert!(cpu.restore_cpu(ready(3).save_cpu().unwrap()).is_err());
        assert_eq!(cpu.save_cpu().unwrap(), before);
        let mut restored =
            BlockingCore::new(32, 0, CpuClock::new(Tick(2)).unwrap()).with_machine_mode(true);
        restored.restore_cpu(before).unwrap();
        assert_eq!(
            cpu.on_event(3, SourceEvent::Wake),
            restored.on_event(3, SourceEvent::Wake)
        );
        assert_eq!(cpu.pc(), 4);
        assert_eq!(cpu.arch.registers[3], 42);
        assert_eq!(restored.arch.registers, cpu.arch.registers);
    }

    #[test]
    fn restored_interrupt_sample_tracks_the_next_external_line_change() {
        let cycle = crate::clock::CpuClock::new(crate::clock::Tick(1)).unwrap();
        for pipeline in [false, true] {
            let make_cpu = |level: bool| -> Box<dyn CoreModel> {
                let mut arch = ArchState::new(0, 64);
                arch.machine = Some(crate::machine::Machine::default());
                arch.machine_external = Some(std::rc::Rc::new(std::cell::Cell::new(level)));
                assert!(!arch.sample_interrupt(arch.interrupt_lines(0)).unwrap());
                if pipeline {
                    Box::new(FiveStageCore::new(arch, cycle))
                } else {
                    let mut cpu = BlockingCore::from_arch(arch, cycle);
                    cpu.phase = Phase::Execute(Ok(0x3440_21f3));
                    Box::new(cpu)
                }
            };
            let saved = make_cpu(true).save_cpu().unwrap();
            assert_eq!(saved["arch"]["machine"]["device_pending"], 1 << 11);
            let mut cpu = make_cpu(false);
            let before = cpu.save_cpu().unwrap();
            assert_eq!(before["arch"]["machine"]["device_pending"], 0);
            for (field, mask) in [
                ("device_pending", 1 << 1),
                ("software_pending", 1 << 7),
                ("mie", 1 << 13),
                ("mideleg", 1 << 11),
                ("medeleg", 1 << 11),
                ("status", 2 << 11),
                ("status", 1 << 20),
            ] {
                let mut invalid = saved.clone();
                invalid["arch"]["machine"][field] = mask.into();
                assert!(cpu.restore_cpu(invalid).is_err(), "{field}={mask:#x}");
                assert_eq!(cpu.save_cpu().unwrap(), before);
            }
            cpu.restore_cpu(saved.clone()).unwrap();
            assert_eq!(cpu.save_cpu().unwrap(), saved);
            cpu.pause_fetch(true);
            cpu.on_event(1, SourceEvent::Wake);
            if pipeline {
                let resumed = cpu.save_cpu().unwrap();
                assert_eq!(resumed["arch"]["machine"]["device_pending"], 0);
            } else {
                assert_eq!(cpu.report().commits[0].writeback.unwrap().value, 0);
            }
        }
    }

    #[test]
    fn pipeline_restore_rejects_waits_after_the_last_cpu_event() {
        let mut arch = ArchState::new(0, 64);
        arch.machine = Some(crate::machine::Machine::default());
        arch.machine_external = Some(Default::default());
        let cycle = crate::clock::CpuClock::new(crate::clock::Tick(2)).unwrap();
        let mut cpu = FiveStageCore::new(arch, cycle);
        let before = cpu.save_cpu().unwrap();
        let mut invalid = before.clone();
        invalid["arch"]["waiting_since"] = 1.into();
        assert!(cpu.restore_cpu(invalid).is_err());
        assert_eq!(cpu.save_cpu().unwrap(), before);
    }

    #[test]
    fn frozen_unaligned_memory_timing_baselines() {
        let base = 0x8000_0000;
        for (bytes, expected) in [
            (
                include_bytes!("../tests/baselines/p2/rv64i.elf").as_slice(),
                [416, 772],
            ),
            (
                include_bytes!("../tests/baselines/p2/loop.elf").as_slice(),
                [742, 1402],
            ),
        ] {
            let image = crate::elf::load_at(bytes, base..base + 4096, base + 4080, 16).unwrap();
            for (latency, tick) in [3, 7].into_iter().zip(expected) {
                let mut cpu = BlockingCore::new(
                    image.entry,
                    image.initial_sp(),
                    crate::clock::CpuClock::new(crate::clock::Tick(2)).unwrap(),
                );
                let mut system = System::new(vec![0]).unwrap();
                system
                    .mount(Route {
                        base,
                        target: Target::FixedRam {
                            bandwidth: None,
                            issue_interval: crate::clock::Tick(0),
                            size_bytes: 4096,
                            capacity: 1,
                            latency,
                        },
                    })
                    .unwrap();
                system
                    .mount(Route {
                        base: 0x10_0000,
                        target: Target::ExitMmio {
                            width: 4,
                            latency: 1,
                        },
                    })
                    .unwrap();
                for segment in &image.segments {
                    system.load_ram(segment.address, &segment.data).unwrap();
                }
                system.add_cpu_source(0, 0, &mut cpu).unwrap();
                let run = system
                    .run(RunLimits {
                        events: 10_000,
                        ticks: u64::MAX,
                    })
                    .unwrap();
                assert_eq!((run.stop, run.tick), (StopReason::Exit(0), tick));
            }
        }
    }

    fn program(
        cpu: &mut BlockingCore,
        words: &[u32],
        latency: u64,
        limits: RunLimits,
    ) -> RunResult {
        let mut machine = System::new(vec![0]).unwrap();
        machine
            .mount(Route {
                base: 0,
                target: Target::FixedRam {
                    bandwidth: None,
                    issue_interval: crate::clock::Tick(0),
                    size_bytes: 64,
                    latency,
                    capacity: 1,
                },
            })
            .unwrap();
        machine
            .mount(Route {
                base: 64,
                target: Target::ExitMmio {
                    width: 8,
                    latency: 4,
                },
            })
            .unwrap();
        let bytes: Vec<_> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
        machine.load_ram(0, &bytes).unwrap();
        machine.load_ram(32, &42u64.to_le_bytes()).unwrap();
        machine.add_cpu_source(0, 0, cpu).unwrap();
        machine.run(limits).unwrap()
    }

    const LIMITS: RunLimits = RunLimits {
        events: 100,
        ticks: u64::MAX,
    };
    const PROGRAM: &[u32] = &[LD, ADDI, SD];

    #[test]
    fn fetch_execute_data_and_exit_ack_timeline() {
        let mut cpu = BlockingCore::new(
            0,
            32,
            crate::clock::CpuClock::new(crate::clock::Tick(2)).unwrap(),
        );
        let result = program(&mut cpu, PROGRAM, 3, LIMITS);
        assert_eq!((result.stop, result.tick), (StopReason::Exit(42), 22));
        let transfers: Vec<_> = result
            .transactions
            .iter()
            .map(|tx| {
                (
                    tx.request.id,
                    tx.request.address.0,
                    &tx.request.operation,
                    tx.arrived_at,
                    tx.completed_at.unwrap(),
                )
            })
            .collect();
        assert_eq!(
            transfers,
            [
                (0, 0, &Operation::Fetch { size: 4 }, 0, 3),
                (1, 32, &Operation::Read { size: 8 }, 5, 8),
                (2, 4, &Operation::Fetch { size: 4 }, 8, 11),
                (3, 8, &Operation::Fetch { size: 4 }, 13, 16),
                (
                    4,
                    64,
                    &Operation::Write {
                        data: vec![42, 0, 0, 0, 0, 0, 0, 0],
                    },
                    18,
                    22,
                ),
            ]
        );
        assert_eq!(
            cpu.commits(),
            [
                Commit {
                    at: 8,
                    pc: 0,
                    instruction: LD,
                    writeback: Some(RegisterWrite {
                        register: 3,
                        value: 42,
                    }),
                },
                Commit {
                    at: 13,
                    pc: 4,
                    instruction: ADDI,
                    writeback: None,
                },
                Commit {
                    at: 22,
                    pc: 8,
                    instruction: SD,
                    writeback: None,
                },
            ]
        );
        assert_eq!(cpu.pc(), 12);
        assert_eq!(cpu.registers()[..4], [0, 0, 32, 42]);
    }

    #[test]
    fn repeated_runs_reproduce_the_trace_and_ram_latency_moves_commits() {
        let mut first = BlockingCore::new(
            0,
            32,
            crate::clock::CpuClock::new(crate::clock::Tick(2)).unwrap(),
        );
        let mut repeated = BlockingCore::new(
            0,
            32,
            crate::clock::CpuClock::new(crate::clock::Tick(2)).unwrap(),
        );
        let mut slower = BlockingCore::new(
            0,
            32,
            crate::clock::CpuClock::new(crate::clock::Tick(2)).unwrap(),
        );
        let result = program(&mut first, PROGRAM, 3, LIMITS);
        assert_eq!(program(&mut repeated, PROGRAM, 3, LIMITS), result);
        assert_eq!(repeated.commits(), first.commits());

        let slower_result = program(&mut slower, PROGRAM, 6, LIMITS);
        assert_eq!(
            (slower_result.stop, slower_result.tick),
            (StopReason::Exit(42), 34)
        );
        for ((baseline, slow), expected_tick) in first
            .commits()
            .iter()
            .zip(slower.commits())
            .zip([14, 22, 34])
        {
            assert_eq!(
                *slow,
                Commit {
                    at: expected_tick,
                    ..*baseline
                }
            );
        }
        assert_eq!(slower.commits().len(), 3);
    }

    #[test]
    fn budgets_preserve_the_last_committed_state() {
        let mut before_load_response = BlockingCore::new(
            0,
            32,
            crate::clock::CpuClock::new(crate::clock::Tick(2)).unwrap(),
        );
        let result = program(
            &mut before_load_response,
            PROGRAM,
            3,
            RunLimits {
                events: 9,
                ..LIMITS
            },
        );
        assert_eq!((result.stop, result.tick), (StopReason::EventLimit, 8));
        assert_eq!(result.transactions[1].completed_at, Some(8));
        assert!(before_load_response.commits().is_empty());
        assert_eq!(before_load_response.registers()[3], 0);

        let mut before_exit_ack = BlockingCore::new(
            0,
            32,
            crate::clock::CpuClock::new(crate::clock::Tick(2)).unwrap(),
        );
        let result = program(
            &mut before_exit_ack,
            PROGRAM,
            3,
            RunLimits {
                ticks: 21,
                ..LIMITS
            },
        );
        assert_eq!((result.stop, result.tick), (StopReason::TickLimit, 21));
        assert_eq!(result.transactions[4].accepted_at, Some(18));
        assert_eq!(result.transactions[4].completed_at, None);
        assert_eq!(
            before_exit_ack
                .commits()
                .iter()
                .map(|commit| commit.at)
                .collect::<Vec<_>>(),
            [8, 13]
        );
        assert_eq!(before_exit_ack.pc(), 8);
    }

    #[test]
    fn addressing_faults_capture_instruction_pc_and_access_address() {
        // Fetch alignment, data alignment, and a routed data fault are delivered
        // at different stages of the instruction.
        for (entry, stack, tick, addr, reason, transactions) in [
            (2, 32, 0, 2, "Misaligned(Fetch)", 0),
            (0, 33, 5, 33, "Misaligned(Read)", 1),
            (0, 128, 6, 128, "AccessFault(Read): Unmapped", 2),
            (128, 32, 1, 128, "AccessFault(Fetch): Unmapped", 1),
        ] {
            let mut cpu = BlockingCore::new(
                entry,
                stack,
                crate::clock::CpuClock::new(crate::clock::Tick(2)).unwrap(),
            );
            let result = program(&mut cpu, PROGRAM, 3, LIMITS);
            assert_eq!(result.tick, tick);
            assert_eq!(
                result.stop,
                StopReason::SourceStopped {
                    source: 0,
                    reason: reason.into()
                }
            );
            assert_eq!(result.transactions.len(), transactions);
            let fault = cpu.fault().unwrap();
            assert_eq!(
                (fault.pc, fault.addr, fault.reason.as_str()),
                (entry, Some(addr), reason)
            );
            assert!(fault.architectural.is_some());
            assert_eq!(cpu.pc(), entry);
            assert!(cpu.commits().is_empty());
        }
    }

    #[test]
    fn overflowing_execution_tick_stops_at_fetch_delivery() {
        let mut cpu = BlockingCore::new(
            0,
            32,
            crate::clock::CpuClock::new(crate::clock::Tick(u64::MAX)).unwrap(),
        );
        let result = program(&mut cpu, PROGRAM, 3, LIMITS);
        assert_eq!(result.tick, 3);
        assert_eq!(
            result.stop,
            StopReason::SourceStopped {
                source: 0,
                reason: "execution tick overflow: 3 + 18446744073709551615".into(),
            }
        );
        assert_eq!(cpu.fault(), None);
        assert!(cpu.commits().is_empty());
    }

    #[test]
    fn trap_requests_reservation_clear_before_fetching_handler() {
        let mut cpu = BlockingCore::new(
            0,
            64,
            crate::clock::CpuClock::new(crate::clock::Tick(1)).unwrap(),
        )
        .with_machine_mode(true);
        cpu.phase = Phase::Execute(Ok(0x0000_0001));
        let actions = cpu.on_event(0, SourceEvent::Wake);
        assert!(
            matches!(actions.first(), Some(SourceAction::ClearReservation)),
            "{actions:?}"
        );
    }
}
