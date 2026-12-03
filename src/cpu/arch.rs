use super::*;

pub(crate) struct ArchState {
    pub(crate) machine: Option<crate::machine::Machine>,
    pub(crate) timer: Option<crate::timer::Line>,
    pub(super) timer_interrupts: u64,
    timer_pending: bool,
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
            machine: None,
            timer: None,
            timer_interrupts: 0,
            timer_pending: false,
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

    pub(super) fn report(&self) -> CoreReport<'_> {
        CoreReport {
            commits: &self.commits,
            committed: self.committed,
            timer_interrupts: self.timer_interrupts,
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

    pub(super) fn counters(&self, at: u64, cycle: u64) -> crate::machine::CounterValues {
        crate::machine::CounterValues {
            cycle: at / cycle,
            time: self
                .timer
                .as_ref()
                .map_or(at, |timer| timer.borrow().time(at)),
            instret: self.committed,
        }
    }

    pub(super) fn fetch_address(&self, pc: u64) -> Result<u64, riscv::Fault> {
        let address = riscv::fetch_address(pc)?;
        if let Some(machine) = &self.machine {
            machine.check_access(pc, address, 4, riscv::AccessKind::Fetch)?;
        }
        Ok(address)
    }

    pub(super) fn check_data(&self, pending: &Pending) -> Result<(), Fault> {
        let Some(machine) = &self.machine else {
            return Ok(());
        };
        let (address, size, kind) = pending.location();
        machine
            .check_access(pending.pc(), address, size, kind)
            .map_err(|fault| isa_fault(fault, None))?;
        if let Access::Atomic { kind, .. } = pending.access()
            && !matches!(
                kind,
                crate::memory::AtomicKind::LoadReserved
                    | crate::memory::AtomicKind::StoreConditional
            )
            && machine
                .check_access(pending.pc(), address, size, riscv::AccessKind::Read)
                .is_err()
        {
            return Err(isa_fault(
                riscv::Fault {
                    pc: pending.pc(),
                    reason: riscv::FaultReason::AccessFault(riscv::AccessKind::Write),
                    address: Some(address),
                },
                None,
            ));
        }
        Ok(())
    }

    pub(super) fn timer_level(&self, at: u64) -> bool {
        self.timer
            .as_ref()
            .is_some_and(|timer| timer.borrow().pending(at))
    }

    pub(super) fn needs_interrupt_boundary(&self, level: bool) -> bool {
        self.machine
            .as_ref()
            .is_some_and(|m| self.timer_pending != level || m.interrupt_eligible(level))
    }

    pub(super) fn sample_interrupt(&mut self, level: bool) -> Result<bool, Fault> {
        let Some(machine) = &mut self.machine else {
            return Ok(false);
        };
        self.timer_pending = level;
        if let Some(observer) = &mut self.observer
            && let Err(reason) = observer.timer_pending(level)
        {
            self.observation_error = Some(reason.clone());
            return Err(Fault {
                reason,
                pc: self.pc,
                addr: None,
                architectural: None,
            });
        }
        if let Some(vector) = machine.timer_interrupt(self.pc, level) {
            let state = machine.snapshot();
            self.timer_interrupts +=
                u64::from(state.privilege == 3 && state.mcause == ((1 << 63) | 7));
            self.enter_vector(self.pc, vector)?;
            return Ok(true);
        }
        Ok(false)
    }

    pub(super) fn handle_fault(&mut self, fault: &Fault) -> Result<bool, Fault> {
        if let (Some(machine), Some(architectural)) = (&mut self.machine, fault.architectural)
            && let Some(vector) = machine.enter(&architectural)
        {
            self.enter_vector(fault.pc, vector)?;
            return Ok(true);
        }
        Ok(false)
    }

    fn enter_vector(&mut self, pc: u64, vector: u64) -> Result<(), Fault> {
        if let Some(observer) = &mut self.observer {
            let trap = crate::observation::Trap {
                pc,
                next_pc: vector,
                registers: self.registers,
                machine: self.machine.as_ref().expect("trap state").snapshot(),
            };
            if let Err(reason) = observer.trapped(&trap) {
                self.observation_error = Some(reason.clone());
                return Err(Fault {
                    reason,
                    pc,
                    addr: None,
                    architectural: None,
                });
            }
        }
        self.pc = vector;
        Ok(())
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
            (
                Access::Atomic {
                    address,
                    width,
                    kind,
                    operand,
                },
                ResponseResult::ReadData(data),
            ) if data.len() == width.bytes() => {
                let mut bytes = [0; 8];
                bytes[..data.len()].copy_from_slice(data);
                let stored = kind.stored_value(*width, u64::from_le_bytes(bytes), *operand);
                if stored.is_none() && *kind != crate::memory::AtomicKind::LoadReserved {
                    return None;
                }
                Some(crate::observation::MemoryEffect {
                    address: *address,
                    write: stored.is_some(),
                    data: stored.map_or_else(
                        || data.clone(),
                        |v| v.to_le_bytes()[..width.bytes()].to_vec(),
                    ),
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
        service: Option<crate::m5::Operation>,
        clock: Option<crate::machine::ClockSample>,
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
                machine: self.machine.as_ref().map(crate::machine::Machine::snapshot),
                clock,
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
