use super::*;

pub(crate) struct ArchState {
    pub(super) roi_boundary: Option<(bool, crate::memory::Counters)>,
    pub(super) pc: u64,
    pub(super) registers: [u64; 32],
    pub(super) commits: Vec<Commit>,
    pub(super) committed: u64,
    retain_trace: bool,
    pub(super) fault: Option<Fault>,
    pub(super) experiment: Option<crate::experiment::Experiment>,
    pub(super) instruction_limit: bool,
    pub(super) observer: Option<Box<dyn crate::observation::Observer>>,
    pub(super) observation_error: Option<String>,
}

impl ArchState {
    pub(crate) fn new(entry: u64, stack_pointer: u64) -> Self {
        let mut registers = [0; 32];
        registers[2] = stack_pointer;
        Self {
            roi_boundary: None,
            pc: entry,
            registers,
            commits: Vec::new(),
            committed: 0,
            retain_trace: true,
            fault: None,
            experiment: None,
            instruction_limit: false,
            observer: None,
            observation_error: None,
        }
    }

    pub(crate) fn with_trace(mut self, retain: bool) -> Self {
        self.retain_trace = retain;
        self
    }

    pub(crate) fn with_experiment(mut self, experiment: crate::experiment::Experiment) -> Self {
        self.experiment = Some(experiment);
        self
    }

    pub(crate) fn with_observer(
        mut self,
        observer: impl crate::observation::Observer + 'static,
    ) -> Self {
        self.observer = Some(Box::new(observer));
        self
    }

    pub(super) fn report(&self, timer_interrupts: u64) -> CoreReport<'_> {
        CoreReport {
            commits: &self.commits,
            committed: self.committed,
            timer_interrupts,
            fault: self.fault.as_ref(),
            observation_error: self.observation_error.as_deref(),
            instruction_limit: self.instruction_limit,
            exit: self
                .experiment
                .as_ref()
                .and_then(crate::experiment::Experiment::exit),
            regions: self
                .experiment
                .as_ref()
                .map_or(&[], crate::experiment::Experiment::regions),
        }
    }

    pub(super) fn memory_effect(
        &self,
        pending: &Pending,
        result: &ResponseResult,
    ) -> Option<crate::observation::MemoryEffect> {
        self.observer.as_ref()?;
        match (pending.access(), result) {
            (Access::Read { address, .. }, ResponseResult::ReadData(data)) => {
                Some(crate::observation::MemoryEffect {
                    address: *address,
                    write: false,
                    data: data.clone(),
                })
            }
            (Access::Write { address, data }, ResponseResult::WriteAck) => {
                Some(crate::observation::MemoryEffect {
                    address: *address,
                    write: true,
                    data: data.clone(),
                })
            }
            _ => None,
        }
    }

    pub(super) fn retire(
        &mut self,
        at: u64,
        commit: riscv::Commit,
        memory: Option<crate::observation::MemoryEffect>,
        timing: &Timing,
        machine: Option<&crate::machine::Machine>,
        service: Option<crate::m5::Operation>,
    ) -> Result<(), Fault> {
        match service {
            Some(crate::m5::Operation::WorkBegin) => {
                self.roi_boundary = Some((true, crate::memory::counters(timing)))
            }
            Some(crate::m5::Operation::WorkEnd) => {
                self.roi_boundary = Some((false, crate::memory::counters(timing)))
            }
            _ => (),
        }
        self.committed = self.committed.checked_add(1).ok_or_else(|| Fault {
            reason: "commit count overflow".into(),
            pc: commit.pc,
            addr: None,
            architectural: None,
        })?;
        commit.apply(&mut self.pc, &mut self.registers);
        if self.retain_trace {
            self.commits.push(Commit {
                at,
                pc: commit.pc,
                instruction: commit.instruction,
                writeback: commit
                    .register_write
                    .map(|(register, value)| RegisterWrite {
                        register: register as u64,
                        value,
                    }),
            });
        }
        if let Some(observer) = &mut self.observer {
            let retirement = crate::observation::Retirement {
                pc: commit.pc,
                instruction: commit.instruction,
                next_pc: self.pc,
                registers: self.registers,
                memory,
                service,
                machine: machine.map(crate::machine::Machine::snapshot),
            };
            if let Err(error) = observer.retired(&retirement) {
                self.observation_error = Some(error.clone());
                return Err(Fault {
                    reason: error,
                    pc: commit.pc,
                    addr: None,
                    architectural: None,
                });
            }
        }
        Ok(())
    }

    pub(super) fn service(
        &mut self,
        at: u64,
        pc: u64,
        op: crate::m5::Operation,
    ) -> Result<riscv::Commit, Fault> {
        let value = self
            .experiment
            .as_mut()
            .expect("decoded enabled service")
            .execute(
                op,
                [
                    self.registers[crate::m5::ARG0],
                    self.registers[crate::m5::ARG1],
                ],
                at,
                self.committed,
            )
            .map_err(|reason| Fault {
                reason,
                pc,
                addr: None,
                architectural: None,
            })?;
        Ok(riscv::Commit {
            pc,
            instruction: op.instruction(),
            next_pc: pc.wrapping_add(4),
            register_write: Some((crate::m5::RESULT, value)),
        })
    }

    pub(super) fn stop_on_fault(&mut self, fault: Fault) -> SourceAction {
        if let (Some(observer), Some(architectural)) = (&mut self.observer, &fault.architectural)
            && let Err(error) = observer.faulted(architectural)
        {
            self.observation_error = Some(error);
        }
        let reason = fault.reason.clone();
        self.fault = Some(fault);
        SourceAction::Stop(reason)
    }
}
