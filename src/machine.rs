use crate::riscv::{AccessKind, Commit, Fault, FaultReason};

mod pmp;
mod sv39;
use crate::address::VirtualAddress;
pub use sv39::Sv39Config;
pub(crate) use sv39::{Translation, TranslationRequest, Walk};
#[cfg(test)]
mod privilege_tests;
#[cfg(test)]
mod sv39_tests;

const SIE: u64 = 1 << 1;
const MIE: u64 = 1 << 3;
const SPIE: u64 = 1 << 5;
const MPIE: u64 = 1 << 7;
const SPP: u64 = 1 << 8;
const MPP: u64 = 3 << 11;
const FS: u64 = 3 << 13;
const MPRV: u64 = 1 << 17;
const SUM: u64 = 1 << 18;
const MXR: u64 = 1 << 19;
const TVM: u64 = 1 << 20;
const TW: u64 = 1 << 21;
const TSR: u64 = 1 << 22;
const UXL64: u64 = 2 << 32;
const SXL64: u64 = 2 << 34;
const SD: u64 = 1 << 63;
const SSTATUS: u64 = SIE | SPIE | SPP | FS;
const MSTATUS: u64 = SSTATUS | MIE | MPIE | MPP | MPRV | TW | TSR;
const S_INTERRUPTS: u64 = (1 << 1) | (1 << 5) | (1 << 9);
const M_INTERRUPTS: u64 = (1 << 3) | (1 << 7) | (1 << 11);
const DEVICE_INTERRUPTS: u64 = M_INTERRUPTS | (1 << 9);
const INTERRUPTS: u64 = S_INTERRUPTS | M_INTERRUPTS;
const COUNTER_ENABLES: u64 = 7;

#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "snake_case")]
#[repr(u8)]
pub enum Privilege {
    User = 0,
    Supervisor = 1,
    Machine = 3,
}

impl Privilege {
    fn from_mpp(status: u64) -> Self {
        match (status & MPP) >> 11 {
            1 => Self::Supervisor,
            3 => Self::Machine,
            _ => Self::User,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Snapshot {
    pub privilege: u64,
    pub mstatus: u64,
    pub mie: u64,
    pub mip: u64,
    pub mtvec: u64,
    pub mscratch: u64,
    pub mepc: u64,
    pub mcause: u64,
    pub mtval: u64,
    pub medeleg: u64,
    pub mideleg: u64,
    pub stvec: u64,
    pub sscratch: u64,
    pub sepc: u64,
    pub scause: u64,
    pub stval: u64,
    pub mcounteren: u64,
    pub scounteren: u64,
    pub satp: u64,
    pub mcountinhibit: u64,
    pub menvcfg: u64,
    pub senvcfg: u64,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct CounterValues {
    pub cycle: u64,
    pub time: u64,
    pub instret: u64,
}

#[derive(Clone, Copy, Debug)]
pub struct ClockSample {
    pub execute_cycle: u64,
    pub execute_time: u64,
    pub commit_cycle: u64,
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
enum Counter {
    Running(u64),
    Inhibited(u64),
}

impl Counter {
    fn value(&self, source: u64) -> u64 {
        match self {
            Self::Running(offset) => source.wrapping_add(*offset),
            Self::Inhibited(value) => *value,
        }
    }

    fn set(&mut self, value: u64, source: u64, inhibited: bool) {
        *self = if inhibited {
            Self::Inhibited(value)
        } else {
            Self::Running(value.wrapping_sub(source))
        };
    }

    fn inhibited(&self) -> bool {
        matches!(self, Self::Inhibited(_))
    }
}

#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
struct TrapBank {
    vector: u64,
    scratch: u64,
    epc: u64,
    cause: u64,
    tval: u64,
}

impl TrapBank {
    fn checkpoint_ready(&self) -> bool {
        self.vector & 2 == 0 && self.epc & 3 == 0
    }

    fn enter(&mut self, pc: u64, cause: u64, tval: u64) -> u64 {
        self.epc = pc & !3;
        self.cause = cause;
        self.tval = tval;
        let base = self.vector & !3;
        if self.vector & 1 != 0 && cause >> 63 != 0 {
            base.wrapping_add(cause.wrapping_mul(4))
        } else {
            base
        }
    }
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
enum Change {
    None,
    WriteCsr { address: u32, value: u64 },
    Return(Privilege),
    Fence(Option<VirtualAddress>, Option<u16>),
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub struct PrivilegedEffect(Change);

impl PrivilegedEffect {
    pub fn refetch(&self) -> bool {
        matches!(
            self.0,
            Change::Return(_)
                | Change::Fence(..)
                | Change::WriteCsr {
                    address: 0x180 | 0x3a0 | 0x3a2 | 0x3b0..=0x3bf,
                    ..
                }
        )
    }
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub struct PrivilegedCommit {
    pub commit: Commit,
    pub effect: PrivilegedEffect,
    clock: Option<(u64, u64)>,
}

impl PrivilegedCommit {
    pub(crate) fn commit(
        self,
        machine: &mut Machine,
        counters: CounterValues,
    ) -> (Commit, Option<ClockSample>) {
        machine.apply(self.effect, counters);
        let clock = self.clock.map(|(execute_cycle, execute_time)| ClockSample {
            execute_cycle,
            execute_time,
            commit_cycle: counters.cycle,
        });
        (self.commit, clock)
    }
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub struct Machine {
    mode: Privilege,
    status: u64,
    mie: u64,
    software_pending: u64,
    device_pending: u64,
    machine: TrapBank,
    supervisor: TrapBank,
    medeleg: u64,
    mideleg: u64,
    mcounteren: u64,
    scounteren: u64,
    cycle: Counter,
    instret: Counter,
    pmp: pmp::Pmp,
    mmu: Option<sv39::Sv39>,
}

impl Default for Machine {
    fn default() -> Self {
        Self {
            mode: Privilege::Machine,
            status: MPP,
            mie: 0,
            software_pending: 0,
            device_pending: 0,
            machine: TrapBank::default(),
            supervisor: TrapBank::default(),
            medeleg: 0,
            mideleg: 0,
            mcounteren: 0,
            scounteren: 0,
            cycle: Counter::Running(0),
            instret: Counter::Running(0),
            pmp: pmp::Pmp::default(),
            mmu: None,
        }
    }
}

impl Machine {
    pub fn with_sv39(config: Sv39Config) -> Self {
        Self {
            mmu: Some(sv39::Sv39::new(config)),
            ..Self::default()
        }
    }

    pub(crate) fn checkpoint_ready(&self) -> bool {
        self.status == self.writable_status(self.status)
            && self.mie & !INTERRUPTS == 0
            && self.software_pending & !S_INTERRUPTS == 0
            && self.device_pending & !DEVICE_INTERRUPTS == 0
            && self.mideleg & !S_INTERRUPTS == 0
            && self.medeleg & !self.exception_delegation_mask() == 0
            && self.mcounteren & !COUNTER_ENABLES == 0
            && self.scounteren & !COUNTER_ENABLES == 0
            && self.machine.checkpoint_ready()
            && self.supervisor.checkpoint_ready()
            && self.pmp.checkpoint_ready()
            && self.mmu.as_ref().is_none_or(sv39::Sv39::checkpoint_ready)
    }

    pub(crate) fn sv39_config(&self) -> Option<Sv39Config> {
        self.mmu.as_ref().map(|m| m.config)
    }

    pub(crate) fn translation_counters(&self) -> Result<crate::memory::Counters, String> {
        self.mmu
            .as_ref()
            .map_or_else(|| Ok(Default::default()), sv39::Sv39::counters)
    }

    fn access_mode(&self, kind: AccessKind) -> Privilege {
        if kind != AccessKind::Fetch && self.status & MPRV != 0 {
            Privilege::from_mpp(self.status)
        } else {
            self.mode
        }
    }

    pub(crate) fn translation_cycles(&self, kind: AccessKind) -> u32 {
        let Some(mmu) = &self.mmu else {
            return 0;
        };
        if self.access_mode(kind) == Privilege::Machine || mmu.satp == 0 {
            return 0;
        }
        if kind == AccessKind::Fetch {
            mmu.config.instruction_lookup_cycles
        } else {
            mmu.config.data_lookup_cycles
        }
    }

    pub(crate) fn translate(&mut self, req: TranslationRequest, at: u64) -> Translation {
        let mode = self.access_mode(req.kind);
        match &mut self.mmu {
            Some(mmu) if mode != Privilege::Machine && mmu.satp != 0 => {
                mmu.start(req, mode, self.status, &self.pmp, at)
            }
            _ => req.physical(req.virtual_address.0, mode, &self.pmp),
        }
    }

    pub(crate) fn resume_walk(
        &mut self,
        walk: Walk,
        response: &crate::memory::ResponseResult,
        at: u64,
    ) -> Translation {
        self.mmu
            .as_mut()
            .expect("active translation")
            .resume(walk, response, &self.pmp, at)
    }

    pub(crate) fn cancel_walk(
        &mut self,
        walk: Walk,
        response: Option<&crate::memory::ResponseResult>,
        at: u64,
    ) {
        self.mmu
            .as_mut()
            .expect("active translation")
            .cancel(walk, response, at);
    }

    fn writable_status(&self, value: u64) -> u64 {
        let mask = (MSTATUS & !MPP)
            | if self.mmu.is_some() {
                TVM | SUM | MXR
            } else {
                0
            };
        (value & mask) | ((Privilege::from_mpp(value) as u64) << 11)
    }

    fn exception_delegation_mask(&self) -> u64 {
        (1 << 19) | 0x3ff | if self.mmu.is_some() { 0xb000 } else { 0 }
    }

    fn supervisor_status_mask(&self) -> u64 {
        SSTATUS | if self.mmu.is_some() { SUM | MXR } else { 0 }
    }

    fn mstatus(&self) -> u64 {
        self.status | SXL64 | UXL64 | if self.status & FS == FS { SD } else { 0 }
    }

    fn mip(&self) -> u64 {
        self.software_pending | self.device_pending
    }

    pub(crate) fn mode(&self) -> Privilege {
        self.mode
    }

    fn mcountinhibit(&self) -> u64 {
        u64::from(self.cycle.inhibited()) | (u64::from(self.instret.inhibited()) << 2)
    }

    fn menvcfg(&self) -> u64 {
        self.mmu.as_ref().map_or(0, |m| m.menvcfg)
    }

    fn senvcfg(&self) -> u64 {
        self.mmu.as_ref().map_or(0, |m| m.senvcfg)
    }

    pub fn snapshot(&self) -> Snapshot {
        Snapshot {
            privilege: self.mode as u64,
            mstatus: self.mstatus(),
            mie: self.mie,
            mip: self.mip(),
            mtvec: self.machine.vector,
            mscratch: self.machine.scratch,
            mepc: self.machine.epc,
            mcause: self.machine.cause,
            mtval: self.machine.tval,
            medeleg: self.medeleg,
            mideleg: self.mideleg,
            stvec: self.supervisor.vector,
            sscratch: self.supervisor.scratch,
            sepc: self.supervisor.epc,
            scause: self.supervisor.cause,
            stval: self.supervisor.tval,
            mcounteren: self.mcounteren,
            scounteren: self.scounteren,
            satp: self.mmu.as_ref().map_or(0, |m| m.satp),
            mcountinhibit: self.mcountinhibit(),
            menvcfg: self.menvcfg(),
            senvcfg: self.senvcfg(),
        }
    }

    pub fn check_access(
        &self,
        pc: u64,
        address: u64,
        size: usize,
        kind: AccessKind,
    ) -> Result<(), Fault> {
        let mode = self.access_mode(kind);
        if self.pmp.permits(mode, kind, address, size) {
            Ok(())
        } else {
            Err(Fault {
                pc,
                reason: FaultReason::AccessFault(kind),
                address: Some(address),
            })
        }
    }

    fn read(&self, csr: u32, counters: CounterValues) -> Option<u64> {
        if (self.mode as u32) < (csr >> 8) & 3 {
            return None;
        }
        if (0xc00..=0xc02).contains(&csr) {
            let bit = 1 << (csr - 0xc00);
            if (self.mode < Privilege::Machine && self.mcounteren & bit == 0)
                || (self.mode == Privilege::User && self.scounteren & bit == 0)
            {
                return None;
            }
        }
        Some(match csr {
            0x100 => self.mstatus() & (self.supervisor_status_mask() | UXL64 | SD),
            0x104 => self.mie & self.mideleg,
            0x105 => self.supervisor.vector,
            0x106 => self.scounteren,
            0x10a => self.senvcfg(),
            0x30a => self.menvcfg(),
            0x140 => self.supervisor.scratch,
            0x141 => self.supervisor.epc,
            0x142 => self.supervisor.cause,
            0x143 => self.supervisor.tval,
            0x144 => self.mip() & self.mideleg,
            0x180 if self.mode == Privilege::Machine || self.status & TVM == 0 => {
                self.mmu.as_ref().map_or(0, |m| m.satp)
            }
            0x300 => self.mstatus(),
            0x301 => crate::riscv::isa::misa(),
            0x302 => self.medeleg,
            0x303 => self.mideleg,
            0x304 => self.mie,
            0x305 => self.machine.vector,
            0x306 => self.mcounteren,
            0x320 => self.mcountinhibit(),
            0x340 => self.machine.scratch,
            0x341 => self.machine.epc,
            0x342 => self.machine.cause,
            0x343 => self.machine.tval,
            0x344 => self.mip(),
            0xb00 | 0xc00 => self.cycle.value(counters.cycle),
            0xc01 => counters.time,
            0xb02 | 0xc02 => self.instret.value(counters.instret),
            0xf11..=0xf15 => 0,
            _ => return self.pmp.read(csr),
        })
    }

    pub fn prepare(
        &self,
        pc: u64,
        instruction: u32,
        registers: &[u64; 32],
        counters: CounterValues,
    ) -> Option<Result<PrivilegedCommit, Fault>> {
        if instruction & 0x7f != 0x73 {
            return None;
        }
        let illegal = || {
            Some(Err(Fault {
                pc,
                reason: FaultReason::IllegalInstruction(instruction),
                address: None,
            }))
        };
        let mut commit = Commit {
            pc,
            instruction,
            next_pc: pc.wrapping_add(4),
            register_write: None,
        };
        let effect = match instruction {
            0x3020_0073 if self.mode == Privilege::Machine => {
                commit.next_pc = self.machine.epc;
                Change::Return(Privilege::Machine)
            }
            0x1020_0073
                if self.mode == Privilege::Machine
                    || (self.mode == Privilege::Supervisor && self.status & TSR == 0) =>
            {
                commit.next_pc = self.supervisor.epc;
                Change::Return(Privilege::Supervisor)
            }
            0x1050_0073
                if self.mode == Privilege::Machine
                    || (self.mode == Privilege::Supervisor && self.status & TW == 0) =>
            {
                Change::None
            }
            0x0000_0073 | 0x0010_0073 => return None,
            _ if instruction & 0xfe00_7fff == 0x1200_0073
                && self.mmu.is_some()
                && (self.mode == Privilege::Machine
                    || (self.mode == Privilege::Supervisor && self.status & TVM == 0)) =>
            {
                let va = ((instruction >> 15) & 31) as usize;
                let asid = ((instruction >> 20) & 31) as usize;
                Change::Fence(
                    (va != 0).then(|| VirtualAddress(registers[va])),
                    (asid != 0).then(|| registers[asid] as u16),
                )
            }
            _ => {
                let op = instruction >> 12 & 7;
                if !crate::riscv::isa::is_csr(instruction) {
                    return illegal();
                }
                let csr = instruction >> 20;
                let Some(old) = self.read(csr, counters) else {
                    return illegal();
                };
                let rs1 = ((instruction >> 15) & 31) as usize;
                let rd = ((instruction >> 7) & 31) as usize;
                if rd != 0 {
                    commit.register_write = Some((rd, old));
                }
                if op & 3 == 1 || rs1 != 0 {
                    if csr >> 10 == 3 {
                        return illegal();
                    }
                    let operand = if op & 4 != 0 || rs1 == 0 {
                        rs1 as u64
                    } else {
                        registers[rs1]
                    };
                    let base = if csr == 0x344 {
                        self.software_pending
                    } else {
                        old
                    };
                    let value = match op & 3 {
                        1 => operand,
                        2 => base | operand,
                        _ => base & !operand,
                    };
                    Change::WriteCsr {
                        address: csr,
                        value,
                    }
                } else {
                    Change::None
                }
            }
        };
        Some(Ok(PrivilegedCommit {
            commit,
            effect: PrivilegedEffect(effect),
            clock: matches!(instruction >> 20, 0x320 | 0xb00 | 0xc00 | 0xc01)
                .then_some((counters.cycle, counters.time)),
        }))
    }

    pub fn apply(&mut self, effect: PrivilegedEffect, counters: CounterValues) {
        match effect.0 {
            Change::None => (),
            Change::Fence(va, asid) => self
                .mmu
                .as_mut()
                .expect("virtual memory fence")
                .fence(va, asid),
            Change::Return(from) => {
                let (mode, ie, pie, pp) = match from {
                    Privilege::Machine => (Privilege::from_mpp(self.status), MIE, MPIE, MPP),
                    Privilege::Supervisor => (
                        if self.status & SPP != 0 {
                            Privilege::Supervisor
                        } else {
                            Privilege::User
                        },
                        SIE,
                        SPIE,
                        SPP,
                    ),
                    Privilege::User => unreachable!(),
                };
                self.mode = mode;
                self.status = (self.status & !(pp | ie | pie)) | ((self.status & pie) >> 4) | pie;
                if mode != Privilege::Machine {
                    self.status &= !MPRV;
                }
            }
            Change::WriteCsr { address, value } => match address {
                0x100 => {
                    let mask = self.supervisor_status_mask();
                    self.status = (self.status & !mask) | (value & mask);
                }
                0x104 => self.mie = (self.mie & !self.mideleg) | (value & self.mideleg),
                0x105 => self.supervisor.vector = value & !2,
                0x106 => self.scounteren = value & COUNTER_ENABLES,
                0x140 => self.supervisor.scratch = value,
                0x141 => self.supervisor.epc = value & !3,
                0x142 => self.supervisor.cause = value,
                0x143 => self.supervisor.tval = value,
                0x144 => {
                    let mask = self.mideleg & (1 << 1);
                    self.software_pending = (self.software_pending & !mask) | (value & mask);
                }
                0x301 => (),
                0x10a | 0x30a => {
                    if let Some(mmu) = &mut self.mmu {
                        if address == 0x10a {
                            mmu.senvcfg = value & sv39::SENVCFG_MASK;
                        } else {
                            mmu.menvcfg = value & sv39::MENVCFG_MASK;
                        }
                    }
                }
                0x180 => {
                    if let Some(mmu) = &mut self.mmu {
                        mmu.set_satp(value);
                    }
                }
                0x300 => self.status = self.writable_status(value),
                0x302 => self.medeleg = value & self.exception_delegation_mask(),
                0x303 => self.mideleg = value & S_INTERRUPTS,
                0x304 => self.mie = value & INTERRUPTS,
                0x305 => self.machine.vector = value & !2,
                0x306 => self.mcounteren = value & COUNTER_ENABLES,
                0x320 => {
                    self.cycle.set(
                        self.cycle.value(counters.cycle),
                        counters.cycle,
                        value & 1 != 0,
                    );
                    let next = counters.instret.wrapping_add(1);
                    self.instret
                        .set(self.instret.value(next), next, value & 4 != 0);
                }
                0x340 => self.machine.scratch = value,
                0x341 => self.machine.epc = value & !3,
                0x342 => self.machine.cause = value,
                0x343 => self.machine.tval = value,
                0x344 => self.software_pending = value & S_INTERRUPTS,
                0xb00 => self
                    .cycle
                    .set(value, counters.cycle, self.cycle.inhibited()),
                0xb02 => self.instret.set(
                    value,
                    counters.instret.wrapping_add(1),
                    self.instret.inhibited(),
                ),
                _ => self.pmp.write(address, value),
            },
        }
    }

    fn trap(&mut self, pc: u64, cause: u64, tval: u64, delegated: bool) -> u64 {
        let old = self.mode;
        if old != Privilege::Machine && delegated {
            self.mode = Privilege::Supervisor;
            self.status = (self.status & !(SPIE | SPP | SIE))
                | ((self.status & SIE) << 4)
                | (u64::from(old == Privilege::Supervisor) << 8);
            self.supervisor.enter(pc, cause, tval)
        } else {
            self.mode = Privilege::Machine;
            self.status = (self.status & !(MPIE | MPP | MIE))
                | ((self.status & MIE) << 4)
                | ((old as u64) << 11);
            self.machine.enter(pc, cause, tval)
        }
    }

    pub(crate) fn wake_pending(&self, devices: u64) -> bool {
        (self.software_pending | devices) & self.mie != 0
    }

    pub(crate) fn timer_enabled(&self) -> bool {
        self.mie & (1 << 7) != 0
    }

    fn interrupt(&self, devices: u64) -> Option<(u64, bool)> {
        let enabled = (self.software_pending | devices) & self.mie;
        let (eligible, delegated) = if enabled & !self.mideleg != 0
            && (self.mode < Privilege::Machine || self.status & MIE != 0)
        {
            (enabled & !self.mideleg, false)
        } else if self.mode == Privilege::User
            || (self.mode == Privilege::Supervisor && self.status & SIE != 0)
        {
            (enabled & self.mideleg, true)
        } else {
            return None;
        };
        let cause = [11, 3, 7, 9, 1, 5]
            .into_iter()
            .find(|cause| eligible & (1 << cause) != 0)?;
        Some(((1 << 63) | cause, delegated))
    }

    pub(crate) fn needs_interrupt_boundary(&self, level: u64) -> bool {
        self.device_pending != level || self.interrupt_eligible(level)
    }

    pub fn interrupt_eligible(&self, devices: u64) -> bool {
        self.interrupt(devices).is_some()
    }

    pub fn sample_interrupt(&mut self, pc: u64, pending: u64) -> Option<u64> {
        self.device_pending = pending;
        let (cause, delegated) = self.interrupt(pending)?;
        Some(self.trap(pc, cause, 0, delegated))
    }

    pub fn enter(&mut self, fault: &Fault) -> Option<u64> {
        let (cause, value) = fault.exception(self.mode)?;
        Some(self.trap(fault.pc, cause, value, self.medeleg & (1 << cause) != 0))
    }
}

impl Fault {
    pub(crate) fn exception(&self, mode: Privilege) -> Option<(u64, u64)> {
        Some(match self.reason {
            FaultReason::Misaligned(AccessKind::Fetch) => (0, self.address.unwrap_or(self.pc)),
            FaultReason::AccessFault(AccessKind::Fetch) => (1, self.address.unwrap_or(self.pc)),
            FaultReason::IllegalInstruction(word) => {
                let bits = if word & 3 == 3 { word } else { word & 0xffff };
                (2, u64::from(bits))
            }
            FaultReason::Breakpoint => (3, self.pc),
            FaultReason::Misaligned(AccessKind::Read) => (4, self.address.unwrap_or(0)),
            FaultReason::AccessFault(AccessKind::Read) => (5, self.address.unwrap_or(0)),
            FaultReason::Misaligned(AccessKind::Write) => (6, self.address.unwrap_or(0)),
            FaultReason::AccessFault(AccessKind::Write) => (7, self.address.unwrap_or(0)),
            FaultReason::PageFault(kind) => (
                match kind {
                    AccessKind::Fetch => 12,
                    AccessKind::Read => 13,
                    AccessKind::Write => 15,
                },
                self.address.unwrap_or(self.pc),
            ),
            FaultReason::EnvironmentCall => (8 + mode as u64, 0),
            FaultReason::ResponseMismatch(_) => return None,
        })
    }
}
