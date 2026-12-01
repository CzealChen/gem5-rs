//! Each wake advances the five latches once, oldest instruction first.
use super::*;
use crate::observation::MemoryEffect;

mod metrics;

type Fetched = (u64, Result<u32, Fault>);
enum ResultSlot {
    Plain(riscv::Commit, Option<MemoryEffect>),
    Exit(riscv::Commit, Option<MemoryEffect>, u64),
    Service(u64, crate::m5::Operation),
    Fault(Fault),
}
enum Mem {
    Ready(ResultSlot),
    Waiting(u64, Pending),
}

enum Stall {
    None,
    Fetch,
    Data,
    LoadUse,
    Control,
}

impl Stall {
    fn charge(&self, timing: &mut Timing, ticks: u64) {
        match self {
            Stall::Fetch => timing.fetch_stall_ticks += ticks,
            Stall::Data => timing.data_stall_ticks += ticks,
            Stall::LoadUse => timing.load_use_stall_ticks += ticks,
            Stall::Control => timing.control_stall_ticks += ticks,
            Stall::None => (),
        }
    }
}

pub(crate) struct FiveStageCore {
    arch: BlockingCore,
    fetch_pc: u64,
    generation: u64,
    outstanding: Option<(u64, u64, u64)>,
    fetched: Option<Fetched>,
    decode: Option<Fetched>,
    execute: Option<Fetched>,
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
    pub(crate) fn new(arch: BlockingCore) -> Self {
        Self {
            fetch_pc: arch.pc,
            arch,
            generation: 0,
            outstanding: None,
            fetched: None,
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

    fn redirect(&mut self, at: u64, pc: u64) {
        self.metrics
            .redirect(at, self.arch.committed + u64::from(self.wb.is_some()) + 2);
        self.metrics.flushed[0] = self.fetched.is_some();
        self.metrics.flushed[1] = self.decode.is_some();
        self.recovering = true;
        self.arch.timing.redirects += 1;
        self.arch.timing.discarded_fetches +=
            u64::from(self.decode.is_some()) + u64::from(self.fetched.is_some());
        self.generation = self.generation.wrapping_add(1);
        self.fetch_pc = pc;
        self.decode = None;
        self.fetched = None;
    }

    fn writeback(&mut self, at: u64, slot: ResultSlot) -> Result<Option<SourceAction>, Fault> {
        let (commit, effect, service, exit) = match slot {
            ResultSlot::Plain(commit, effect) => (commit, effect, None, None),
            ResultSlot::Exit(commit, effect, code) => (commit, effect, None, Some(code)),
            ResultSlot::Fault(fault) => return Err(fault),
            ResultSlot::Service(pc, op) => {
                let arch = &mut self.arch;
                let experiment = arch.experiment.as_mut().expect("decoded enabled service");
                let value = experiment
                    .execute(
                        op,
                        [
                            arch.registers[crate::m5::ARG0],
                            arch.registers[crate::m5::ARG1],
                        ],
                        at,
                        arch.committed,
                    )
                    .map_err(|reason| Fault {
                        pc,
                        reason,
                        addr: None,
                        architectural: None,
                    })?;
                (
                    riscv::Commit {
                        pc,
                        instruction: op.instruction(),
                        next_pc: pc.wrapping_add(4),
                        register_write: Some((crate::m5::RESULT, value)),
                    },
                    None,
                    Some(op),
                    None,
                )
            }
        };
        self.metrics.wb_write = commit
            .register_write
            .map(|(rd, _)| (rd, commit.instruction & 127 == 0x03));
        self.arch.retire(at, commit, effect, service)?;
        self.metrics.advanced[4] = true;
        self.metrics.retire(
            at,
            self.arch.committed,
            self.arch.cycle,
            matches!(
                service,
                Some(crate::m5::Operation::WorkBegin | crate::m5::Operation::WorkEnd)
            ),
        );
        if let Some((begin, mut counters)) = self.arch.take_roi_boundary() {
            counters.extend(self.metrics.counters());
            self.roi_boundary = Some((begin, counters));
        }
        Ok(exit
            .or_else(|| {
                self.arch
                    .experiment()
                    .and_then(|e| e.exit())
                    .map(|e| e.code)
            })
            .map(SourceAction::Exit))
    }

    fn execute_stage(
        &mut self,
        at: u64,
        pc: u64,
        word: Result<u32, Fault>,
        actions: &mut Vec<SourceAction>,
    ) -> Mem {
        self.recovering = false;
        let instruction = match word {
            Ok(instruction) => instruction,
            Err(fault) => return Mem::Ready(ResultSlot::Fault(fault)),
        };
        if self.arch.experiment.is_some()
            && let Some(service) = crate::m5::Operation::decode(instruction)
        {
            return Mem::Ready(ResultSlot::Service(pc, service));
        }
        // WB has already updated the register file. Bypass the result leaving MEM
        // on this edge as well, including the source register of a store.
        let mem_write = match &self.wb {
            Some(ResultSlot::Plain(commit, _)) => commit
                .register_write
                .map(|(rd, _)| (rd, commit.instruction & 127 == 0x03)),
            _ => None,
        };
        let mut registers = self.arch.registers;
        if let Some(ResultSlot::Plain(commit, _)) = &self.wb
            && let Some((rd, value)) = commit.register_write
            && rd != 0
        {
            registers[rd] = value;
        }
        let result = riscv::execute(pc, instruction, &registers);
        if result.is_ok() {
            self.metrics.bypass(instruction, mem_write);
        }
        match result {
            Ok(Step::Commit(commit)) => {
                self.arch.timing.branches +=
                    u64::from(matches!(instruction & 0x7f, 0x63 | 0x67 | 0x6f));
                match instruction & 127 {
                    0x63 => {
                        self.metrics.add(metrics::Counter::ConditionalBranches, 1);
                        self.metrics.add(
                            metrics::Counter::ConditionalRedirects,
                            u64::from(commit.next_pc != pc.wrapping_add(4)),
                        );
                    }
                    0x6f => self.metrics.add(metrics::Counter::Jal, 1),
                    0x67 => self.metrics.add(metrics::Counter::Jalr, 1),
                    _ => (),
                }
                if commit.next_pc != pc.wrapping_add(4) {
                    self.redirect(at, commit.next_pc);
                }
                Mem::Ready(ResultSlot::Plain(commit, None))
            }
            Ok(Step::Memory(pending)) => {
                let id = self.arch.next_id;
                actions.push(self.arch.send_data(at, &pending));
                Mem::Waiting(id, pending)
            }
            Err(fault) => Mem::Ready(ResultSlot::Fault(isa_fault(fault, None))),
        }
    }

    fn edge(&mut self, at: u64, actions: &mut Vec<SourceAction>) -> Result<(), Fault> {
        self.stall
            .charge(&mut self.arch.timing, at - self.arch.last_event);
        self.arch.last_event = at;
        if let Some(slot) = self.wb.take() {
            if let Some(stop) = self.writeback(at, slot)? {
                actions.push(stop);
                self.stopped = true;
                return Ok(());
            }
            if self
                .arch
                .experiment()
                .is_some_and(|e| self.arch.committed >= e.budget())
            {
                self.arch.instruction_limit = true;
                actions.push(SourceAction::Stop("instruction budget exhausted".into()));
                self.stopped = true;
                return Ok(());
            }
        }
        if matches!(self.memory, Some(Mem::Ready(_)))
            && let Some(Mem::Ready(result)) = self.memory.take()
        {
            self.metrics.advanced[3] = true;
            self.wb = Some(result);
        }
        if self.memory.is_none() {
            // m5 produces its value at WB. Hold the dependent stream until then.
            let serialized = matches!(
                self.wb,
                Some(ResultSlot::Service(..) | ResultSlot::Fault(_) | ResultSlot::Exit(..))
            );
            let budget_boundary = self.wb.is_some()
                && self
                    .arch
                    .experiment()
                    .is_some_and(|e| self.arch.committed + 1 >= e.budget());
            if !serialized
                && !budget_boundary
                && let Some((pc, word)) = self.execute.take()
            {
                self.metrics.advanced[2] = true;
                self.memory = Some(self.execute_stage(at, pc, word, actions));
            }
            if self.execute.is_none() {
                self.metrics.advanced[1] = self.decode.is_some();
                self.metrics.advanced[0] = self.fetched.is_some();
                self.execute = self.decode.take();
                self.decode = self.fetched.take();
            }
        }
        if self.fetched.is_none() && self.outstanding.is_none() {
            let pc = self.fetch_pc;
            self.fetch_pc = pc.wrapping_add(4);
            match riscv::fetch_address(pc) {
                Ok(addr) => {
                    self.outstanding = Some((self.arch.next_id, pc, self.generation));
                    actions.push(self.arch.send(at, addr, Operation::Fetch { size: 4 }));
                }
                Err(f) => self.fetched = Some((pc, Err(isa_fault(f, None)))),
            }
        }
        self.stall = if let Some(Mem::Waiting(_, pending)) = &self.memory {
            if self
                .execute
                .as_ref()
                .and_then(|(_, word)| word.as_ref().ok())
                .is_some_and(|word| pending.feeds(*word))
            {
                Stall::LoadUse
            } else {
                Stall::Data
            }
        } else if self.recovering {
            Stall::Control
        } else if self.decode.is_none() && self.outstanding.is_some() {
            Stall::Fetch
        } else {
            Stall::None
        };
        match at.checked_add(self.arch.cycle) {
            Some(next) => actions.push(SourceAction::WakeAt(next)),
            None => actions.push(SourceAction::Stop("execution tick overflow".into())),
        }
        Ok(())
    }

    fn response(&mut self, r: crate::memory::Response) {
        let (response, target) = isa_response(&r.result);
        if let Some((id, pc, generation)) = self.outstanding
            && id == r.id
        {
            self.outstanding = None;
            if self.stopped || generation != self.generation {
                self.arch.timing.discarded_fetches += 1;
            }
            if !self.stopped && self.generation == generation {
                self.fetched = Some((
                    pc,
                    riscv::finish_fetch(pc, response).map_err(|f| isa_fault(f, target)),
                ));
            }
        } else if let Some(Mem::Waiting(expected, _)) = &self.memory {
            assert_eq!(*expected, r.id, "unexpected data response ID");
            let Some(Mem::Waiting(_, p)) = self.memory.take() else {
                unreachable!()
            };
            let effect = self.arch.memory_effect(&p, &r.result);
            self.memory = Some(Mem::Ready(match p.complete(response) {
                Ok(c) => match self.exit.take() {
                    Some(code) => ResultSlot::Exit(c, effect, code),
                    None => ResultSlot::Plain(c, effect),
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
impl Source for FiveStageCore {
    fn take_roi_boundary(&mut self) -> Option<(bool, crate::memory::Counters)> {
        self.roi_boundary.take()
    }
    fn cpu_counters(&self, at: u64) -> crate::memory::Counters {
        let mut timing = self.arch.timing;
        self.stall.charge(&mut timing, at - self.arch.last_event);
        let mut counters = crate::memory::counters(&timing);
        counters.extend(self.metrics.counters());
        counters
    }

    fn defer_exit(&mut self, code: u64) -> bool {
        self.exit = Some(code);
        true
    }
    fn on_event(&mut self, at: u64, event: SourceEvent) -> Vec<SourceAction> {
        let mut actions = Vec::new();
        match event {
            SourceEvent::Response(response) => self.response(response),
            SourceEvent::Wake if !self.stopped => {
                self.metrics.advanced = [false; 5];
                self.metrics.flushed = [false; 5];
                self.metrics.wb_write = None;
                let valid = [
                    self.fetched.is_some() || self.outstanding.is_some(),
                    self.decode.is_some(),
                    self.execute.is_some(),
                    self.memory.is_some(),
                    self.wb.is_some(),
                ];
                let waiting = [
                    self.outstanding.is_some(),
                    false,
                    false,
                    matches!(self.memory, Some(Mem::Waiting(..))),
                    false,
                ];
                let ready_dependency = match (&self.memory, &self.execute) {
                    (Some(Mem::Ready(ResultSlot::Plain(commit, _))), Some((_, Ok(word))))
                        if commit.instruction & 127 == 0x03 =>
                    {
                        commit.register_write.is_some_and(|(rd, _)| {
                            rd != 0 && riscv::source_registers(*word).contains(&Some(rd))
                        })
                    }
                    _ => false,
                };
                if let Some(Mem::Waiting(_, pending)) = &self.memory
                    && self
                        .execute
                        .as_ref()
                        .and_then(|(_, word)| word.as_ref().ok())
                        .is_some_and(|word| pending.feeds(*word))
                {
                    self.metrics.add(metrics::Counter::LoadDependencyWait, 1);
                }
                if let Err(fault) = self.edge(at, &mut actions) {
                    if let (Some(observer), Some(architectural)) =
                        (&mut self.arch.observer, &fault.architectural)
                        && let Err(error) = observer.faulted(architectural)
                    {
                        self.arch.observation_error = Some(error);
                    }
                    actions.push(SourceAction::Stop(fault.reason.clone()));
                    self.arch.fault = Some(fault);
                    self.stopped = true;
                }
                if ready_dependency && !self.metrics.advanced[2] && !self.stopped {
                    self.metrics.add(metrics::Counter::LoadReadyBlocked, 1);
                }
                self.metrics.sample(valid, waiting, self.stopped);
            }
            SourceEvent::Wake => (),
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
        mut observe: impl FnMut(&mut FiveStageCore),
    ) -> (FiveStageCore, Vec<(u64, u64, Operation)>) {
        let experiment = crate::experiment::Experiment::new(crate::experiment::Config {
            tick_femtoseconds: 1000,
            instruction_budget: budget,
        })
        .unwrap();
        let mut cpu = FiveStageCore::new(BlockingCore::new(0, 256, 1).with_experiment(experiment));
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
                                latency(address),
                                words
                                    .get((address / 4) as usize)
                                    .map_or(ResponseResult::Fault(TargetFault::Unmapped), |word| {
                                        ResponseResult::ReadData(word.to_le_bytes().to_vec())
                                    }),
                            ),
                            Operation::Write { .. } => (7, ResponseResult::WriteAck),
                            _ => (7, data.clone()),
                        };
                        requests.push((at, address, operation));
                        deliveries.entry(at + delay).or_default().push(Response {
                            source: 0,
                            id,
                            result,
                        });
                    }
                    SourceAction::Stop(_) | SourceAction::Exit(_) => return (cpu, requests),
                    SourceAction::WakeAt(_) => (),
                    SourceAction::Withdraw { .. } => panic!("unexpected withdrawal"),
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
            ResponseResult::ReadData(41u64.to_le_bytes().to_vec()),
        );
        let data_at = requests
            .iter()
            .find(|(_, _, op)| matches!(op, Operation::Read { .. }))
            .unwrap()
            .0;
        assert_eq!(data_at, 4);
        assert_eq!(
            cpu.arch.commits().iter().map(|c| c.at).collect::<Vec<_>>(),
            [5, 12, 13]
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
        assert_eq!(cpu.arch.fault().unwrap().pc, 12);
    }

    #[test]
    fn load_value_forwards_to_store_data_before_load_writeback() {
        let (cpu, requests) = drive(
            &[0x00013183, 0x00313023, 0],
            u64::MAX,
            ResponseResult::ReadData(41u64.to_le_bytes().to_vec()),
        );
        assert!(requests.iter().any(|(at, address, op)| *at == 10
            && *address == 256
            && *op
                == Operation::Write {
                    data: 41u64.to_le_bytes().to_vec()
                }));
        assert_eq!(
            cpu.arch.commits().iter().map(|c| c.at).collect::<Vec<_>>(),
            [11, 18]
        );
        assert_eq!(cpu.cpu_counters(19)["load_use_stall_ticks"], 7);
        assert_eq!(cpu.cpu_counters(19)["data_stall_ticks"], 7);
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
        assert_eq!(cpu.arch.commits()[0].at, 5);
        assert_eq!(cpu.cpu_counters(8)["branches"], 1);
        assert_eq!(cpu.cpu_counters(8)["redirects"], 1);
        assert_eq!(cpu.cpu_counters(8)["discarded_fetches"], 2);
        assert_eq!(cpu.cpu_counters(8)["fetch_stall_ticks"], 1);
    }

    #[test]
    fn stopped_source_counts_same_generation_fetch_discard() {
        let experiment = crate::experiment::Experiment::new(crate::experiment::Config {
            tick_femtoseconds: 1000,
            instruction_budget: 1,
        })
        .unwrap();
        let mut cpu = FiveStageCore::new(BlockingCore::new(0, 256, 1).with_experiment(experiment));
        cpu.on_event(0, SourceEvent::Wake);
        cpu.on_event(
            1,
            SourceEvent::Response(Response {
                source: 0,
                id: 0,
                result: ResponseResult::ReadData(0x13u32.to_le_bytes().to_vec()),
            }),
        );
        for at in 1..=5 {
            cpu.on_event(at, SourceEvent::Wake);
        }
        let before = cpu.cpu_counters(5)["discarded_fetches"];
        cpu.on_event(
            6,
            SourceEvent::Response(Response {
                source: 0,
                id: 1,
                result: ResponseResult::Fault(TargetFault::Unmapped),
            }),
        );
        assert_eq!(cpu.cpu_counters(6)["discarded_fetches"], before + 1);
        assert_eq!(cpu.arch.committed, 1);
        assert!(cpu.arch.fault().is_none());
    }

    #[test]
    fn stale_fetch_fault_after_redirect_is_consumed_before_refetch() {
        // jal x0,0 keeps returning to the only mapped instruction.
        let mut cpu = FiveStageCore::new(BlockingCore::new(0, 256, 1));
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
            ResponseResult::ReadData(0x6fu32.to_le_bytes().to_vec()),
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
                address: 0,
                ..
            }
        )));
        assert!(cpu.arch.fault().is_none());
    }

    #[test]
    fn neither_exit_nor_instruction_limit_allows_a_younger_store() {
        let store = 0x00313023;
        let (exit, requests) = drive(
            &[crate::m5::Operation::Exit.instruction(), store],
            u64::MAX,
            ResponseResult::WriteAck,
        );
        assert_eq!(exit.arch.experiment().unwrap().exit().unwrap().code, 0);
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
        assert_eq!(cpu.arch.fault().unwrap().pc, 0);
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
