use super::*;

#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) struct ArchState {
    #[serde(skip)]
    pub(crate) boot: Option<crate::boot_stats::BootStats>,
    pub(crate) machine: Option<crate::machine::Machine>,
    #[serde(skip)]
    pub(crate) timer: Option<crate::timer::Line>,
    #[serde(skip)]
    pub(crate) machine_external: Option<std::rc::Rc<std::cell::Cell<bool>>>,
    pub(super) timer_interrupts: u64,
    pub(super) waiting_since: Option<u64>,
    wfi_wait_ticks: u64,
    wfi_wakeups: u64,
    pub(super) roi_boundary: Option<(bool, crate::memory::Counters)>,
    pub(super) pc: u64,
    pub(super) registers: [u64; 32],
    pub(super) commits: Vec<Commit>,
    pub(super) committed: u64,
    retain_trace: bool,
    #[serde(skip)]
    pub(super) fault: Option<Fault>,
    pub(super) experiment: Option<crate::experiment::Experiment>,
    retirement_budget: Option<u64>,
    pub(super) instruction_limit: bool,
    #[serde(skip)]
    pub(super) observer: Option<Box<dyn crate::observation::Observer>>,
    pub(super) observation_error: Option<String>,
    #[serde(skip)]
    trap_reservation_clear: bool,
}

impl ArchState {
    pub(super) fn check_checkpoint(&self) -> Result<(), String> {
        if self.observer.is_some() {
            return Err("cannot checkpoint a CPU with an active observer".into());
        }
        if self.fault.is_some()
            || self.observation_error.is_some()
            || self.trap_reservation_clear
            || self.registers[0] != 0
            || self.pc & 3 != 0
            || self.machine.as_ref().is_some_and(|m| !m.checkpoint_ready())
        {
            return Err("CPU state cannot be checkpointed".into());
        }
        Ok(())
    }

    pub(super) fn rebind(&mut self, previous: &mut Self, last_event: u64) -> Result<(), String> {
        previous.check_checkpoint()?;
        self.check_checkpoint()?;
        if previous.retain_trace != self.retain_trace
            || previous.retirement_budget != self.retirement_budget
            || previous.machine.as_ref().map(|m| m.sv39_config())
                != self.machine.as_ref().map(|m| m.sv39_config())
            || previous.experiment.is_some() != self.experiment.is_some()
        {
            return Err("CPU configuration mismatch".into());
        }
        if self
            .waiting_since
            .is_some_and(|start| start > last_event || !previous.can_wait_for_interrupt())
        {
            return Err("invalid interrupt wait state".into());
        }
        self.boot = previous.boot.take();
        self.timer = previous.timer.take();
        self.machine_external = previous.machine_external.take();
        Ok(())
    }

    pub(crate) fn new(entry: u64, stack_pointer: u64) -> Self {
        let mut registers = [0; 32];
        registers[2] = stack_pointer;
        Self {
            boot: None,
            machine: None,
            timer: None,
            machine_external: None,
            timer_interrupts: 0,
            waiting_since: None,
            wfi_wait_ticks: 0,
            wfi_wakeups: 0,
            roi_boundary: None,
            pc: entry,
            registers,
            commits: Vec::new(),
            committed: 0,
            retain_trace: true,
            fault: None,
            experiment: None,
            retirement_budget: None,
            instruction_limit: false,
            observer: None,
            observation_error: None,
            trap_reservation_clear: false,
        }
    }

    pub(crate) fn with_boot_arguments(mut self, hart: u64, dtb: u64, budget: u64) -> Self {
        self.registers[10] = hart;
        self.registers[11] = dtb;
        self.retirement_budget = Some(budget);
        self
    }

    pub(super) fn budget_reached(&self, pending: u64) -> bool {
        self.retirement_budget
            .is_some_and(|budget| self.committed.saturating_add(pending) >= budget)
    }

    pub(super) fn retirement_stop(&mut self, mmio_exit: Option<u64>) -> Option<SourceAction> {
        if let Some(code) =
            mmio_exit.or_else(|| self.experiment.as_ref()?.exit().map(|exit| exit.code))
        {
            return Some(SourceAction::Exit(code));
        }
        self.instruction_limit = self.budget_reached(0);
        self.instruction_limit
            .then(|| SourceAction::Stop("instruction budget exhausted".into()))
    }

    pub(crate) fn with_trace(mut self, retain: bool) -> Self {
        self.retain_trace = retain;
        self
    }

    pub(crate) fn with_experiment(mut self, experiment: crate::experiment::Experiment) -> Self {
        self.retirement_budget = Some(experiment.budget());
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
            hart: self.boot.as_ref().and(self.machine.as_ref()).map(|m| {
                crate::boot_stats::HartState {
                    pc: self.pc,
                    registers: self.registers,
                    csrs: m.snapshot(),
                }
            }),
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

    pub(super) fn counters(
        &self,
        at: u64,
        cycle: crate::clock::CpuClock,
    ) -> crate::machine::CounterValues {
        crate::machine::CounterValues {
            cycle: at / cycle.period().0,
            time: self
                .timer
                .as_ref()
                .map_or(at, |timer| timer.borrow().time(at)),
            instret: self.committed,
        }
    }

    pub(super) fn lookup_tick(
        &self,
        at: u64,
        cycle: crate::clock::CpuClock,
        kind: riscv::AccessKind,
    ) -> Option<u64> {
        let cycles = self
            .machine
            .as_ref()
            .map_or(0, |m| m.translation_cycles(kind));
        cycle
            .after_cycles(crate::clock::Tick(at), u64::from(cycles))
            .map(|t| t.0)
    }

    pub(super) fn fetch_translation(&mut self, pc: u64, at: u64) -> Translation {
        if let Err(fault) = riscv::fetch_address(pc) {
            return Translation::Fault(fault);
        }
        self.translate(
            TranslationRequest {
                pc,
                virtual_address: VirtualAddress(pc),
                size: 4,
                kind: riscv::AccessKind::Fetch,
                read_modify_write: false,
            },
            at,
        )
    }

    pub(super) fn data_translation(&mut self, pending: &Pending, at: u64) -> Translation {
        let (va, size, kind) = pending.location();
        let rmw = matches!(pending.access(), Access::Atomic { kind, .. } if !matches!(kind, crate::memory::AtomicKind::LoadReserved | crate::memory::AtomicKind::StoreConditional));
        self.translate(
            TranslationRequest {
                pc: pending.pc(),
                virtual_address: VirtualAddress(va),
                size,
                kind,
                read_modify_write: rmw,
            },
            at,
        )
    }

    fn translate(&mut self, req: TranslationRequest, at: u64) -> Translation {
        self.machine.as_mut().map_or_else(
            || Translation::Physical(PhysicalAddress(req.virtual_address.0)),
            |machine| machine.translate(req, at),
        )
    }

    pub(super) fn interrupt_lines(&self, at: u64) -> u64 {
        self.timer
            .as_ref()
            .map_or(0, |timer| timer.borrow().interrupts(at))
            | (u64::from(
                self.machine_external
                    .as_ref()
                    .is_some_and(|line| line.get()),
            ) << 11)
    }

    pub(super) fn next_interrupt_wake(
        &self,
        at: u64,
        cycle: crate::clock::CpuClock,
    ) -> Option<InterruptWake> {
        let machine = self.machine.as_ref()?;
        let wake = if machine.wake_pending(self.interrupt_lines(at)) {
            InterruptWake::At(crate::clock::Tick(at))
        } else {
            self.timer
                .as_ref()?
                .borrow()
                .next_event(at, machine.timer_enabled())?
        };
        Some(match wake {
            InterruptWake::At(tick) => cycle
                .edge_at_or_after(tick)
                .map_or(InterruptWake::Overflow, InterruptWake::At),
            InterruptWake::Overflow => InterruptWake::Overflow,
        })
    }

    pub(super) fn waiting_for_interrupt(&mut self, at: u64) -> bool {
        if let Some(start) = self.waiting_since
            && self
                .machine
                .as_ref()
                .is_some_and(|machine| machine.wake_pending(self.interrupt_lines(at)))
        {
            self.waiting_since = None;
            self.wfi_wait_ticks += at - start;
            self.wfi_wakeups += 1;
        }
        self.waiting_since.is_some()
    }

    pub(super) fn has_interrupt_sources(&self) -> bool {
        self.timer.is_some() || self.machine_external.is_some()
    }

    fn can_wait_for_interrupt(&self) -> bool {
        self.machine.is_some()
            && self.has_interrupt_sources()
            && self
                .timer
                .as_ref()
                .is_none_or(|timer| timer.borrow().simulated())
    }

    pub(super) fn extend_counters(
        &self,
        at: u64,
        counts: &mut crate::memory::Counters,
    ) -> Result<(), String> {
        if self.has_interrupt_sources() {
            counts.insert(
                "wfi_wait_ticks".into(),
                self.wfi_wait_ticks + self.waiting_since.map_or(0, |start| at - start),
            );
            counts.insert("wfi_wakeups".into(), self.wfi_wakeups);
        }
        if let Some(machine) = &self.machine {
            counts.extend(machine.translation_counters()?);
        }
        Ok(())
    }

    pub(super) fn needs_interrupt_boundary(&self, level: u64) -> bool {
        self.machine
            .as_ref()
            .is_some_and(|m| m.needs_interrupt_boundary(level))
    }

    pub(super) fn sample_interrupt(&mut self, level: u64) -> Result<bool, Fault> {
        let Some(machine) = &mut self.machine else {
            return Ok(false);
        };
        if let Some(observer) = &mut self.observer
            && let Err(reason) = observer.interrupt_lines(level)
        {
            self.observation_error = Some(reason.clone());
            return Err(Fault {
                reason,
                pc: self.pc,
                addr: None,
                architectural: None,
            });
        }
        if let Some(vector) = machine.sample_interrupt(self.pc, level) {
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
        self.trap_reservation_clear = true;
        if let Some(boot) = &self.boot {
            boot.trapped(pc, vector, self.machine.as_ref().unwrap(), &self.registers);
        }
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

    pub(super) fn take_trap_reservation_clear(&mut self) -> bool {
        std::mem::take(&mut self.trap_reservation_clear)
    }

    pub(super) fn memory_effect(
        &self,
        pending: &Pending,
        physical: PhysicalAddress,
        result: &ResponseResult,
    ) -> Option<crate::observation::MemoryEffect> {
        self.observer.as_ref()?;
        match (pending.access(), result) {
            (Access::Read { address, .. }, ResponseResult::ReadData(data)) => {
                Some(crate::observation::MemoryEffect {
                    address: *address,
                    physical_address: physical.0,
                    write: false,
                    data: data.to_vec(),
                })
            }
            (Access::Write { address, data }, ResponseResult::WriteAck) => {
                Some(crate::observation::MemoryEffect {
                    address: *address,
                    physical_address: physical.0,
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
                    physical_address: physical.0,
                    write: stored.is_some(),
                    data: stored.map_or_else(
                        || data.to_vec(),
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
        if commit.instruction == 0x1050_0073
            && !self.budget_reached(1)
            && self.can_wait_for_interrupt()
            && self
                .machine
                .as_ref()
                .is_some_and(|machine| !machine.wake_pending(self.interrupt_lines(at)))
        {
            self.waiting_since = Some(at);
        }
        self.committed = self.committed.checked_add(1).ok_or_else(|| Fault {
            reason: "commit count overflow".into(),
            pc: commit.pc,
            addr: None,
            architectural: None,
        })?;
        commit.apply(&mut self.pc, &mut self.registers);
        if let Some(boot) = &self.boot {
            boot.retired(
                commit.pc,
                commit.instruction,
                self.machine.as_ref().unwrap().mode(),
            );
        }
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
