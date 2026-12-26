use super::{AccessKind, Fault, FaultReason, Privilege, pmp::Pmp};
use crate::address::{PhysicalAddress, VirtualAddress};
use crate::memory::{Operation, ResponseResult};
use std::num::NonZeroUsize;
mod tlb;
mod walker;
use tlb::Tlb;
pub(crate) use walker::Walk;

const ROOT_LEVEL: u8 = 2;
const PPN: u64 = (1 << 44) - 1;
const VALID: u64 = 1;
const READ: u64 = 2;
const WRITE: u64 = 4;
const EXEC: u64 = 8;
const USER: u64 = 16;
const GLOBAL: u64 = 32;
const ACCESSED: u64 = 64;
const DIRTY: u64 = 128;
pub(super) const ADUE: u64 = 1 << 61;
pub(super) const SENVCFG_MASK: u64 = 1;
pub(super) const MENVCFG_MASK: u64 = ADUE | SENVCFG_MASK;

fn canonical(va: u64) -> bool {
    ((va << 25) as i64 >> 25) as u64 == va
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Sv39Config {
    pub instruction_entries: NonZeroUsize,
    pub data_entries: NonZeroUsize,
    pub instruction_lookup_cycles: u32,
    pub data_lookup_cycles: u32,
    pub walkers: NonZeroUsize,
}

impl Default for Sv39Config {
    fn default() -> Self {
        Self {
            instruction_entries: NonZeroUsize::new(32).unwrap(),
            data_entries: NonZeroUsize::new(32).unwrap(),
            instruction_lookup_cycles: 1,
            data_lookup_cycles: 1,
            walkers: NonZeroUsize::new(2).unwrap(),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct TranslationRequest {
    pub pc: u64,
    pub virtual_address: VirtualAddress,
    pub size: usize,
    pub kind: AccessKind,
    pub read_modify_write: bool,
}

impl TranslationRequest {
    fn fault(self, reason: FaultReason) -> Fault {
        Fault {
            pc: self.pc,
            reason,
            address: Some(self.virtual_address.0),
        }
    }

    pub(super) fn physical(self, pa: u64, mode: Privilege, pmp: &Pmp) -> Translation {
        if pmp.permits(mode, self.kind, pa, self.size)
            && (!self.read_modify_write || pmp.permits(mode, AccessKind::Read, pa, self.size))
        {
            Translation::Physical(PhysicalAddress(pa))
        } else {
            Translation::Fault(self.fault(FaultReason::AccessFault(self.kind)))
        }
    }
}

#[derive(Debug)]
pub(crate) enum Translation {
    Physical(PhysicalAddress),
    Walk(Walk, PhysicalAddress, Operation),
    Fault(Fault),
    Busy,
    Stale,
}

#[derive(Clone, Copy, Debug)]
struct Context {
    mode: Privilege,
    sum: bool,
    mxr: bool,
    asid: u16,
    root: u64,
    update_ad: bool,
}

#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
struct Entry {
    va_base: u64,
    ppn: u64,
    level: u8,
    flags: u8,
    asid: u16,
    global: bool,
}

impl Entry {
    fn valid_leaf(&self) -> bool {
        let flags = u64::from(self.flags);
        flags & VALID != 0
            && flags & (READ | EXEC) != 0
            && flags & (WRITE | READ) != WRITE
            && self.ppn & (Self::mask(self.level) >> 12) == 0
    }

    fn checkpoint_ready(&self) -> bool {
        let leaf_global = u64::from(self.flags) & GLOBAL != 0;
        self.level <= ROOT_LEVEL
            && self.ppn <= PPN
            && canonical(self.va_base)
            && self.va_base & Self::mask(self.level) == 0
            && self.valid_leaf()
            && u64::from(self.flags) & ACCESSED != 0
            && (self.global == leaf_global || (self.global && self.level < ROOT_LEVEL))
    }

    fn mask(level: u8) -> u64 {
        (1 << (12 + 9 * level)) - 1
    }

    fn contains(self, va: VirtualAddress) -> bool {
        va.0 & !Self::mask(self.level) == self.va_base
    }

    fn allowed(self, req: TranslationRequest, context: Context) -> bool {
        let flags = u64::from(self.flags);
        let user = flags & USER != 0;
        let privilege = match context.mode {
            Privilege::User => user,
            Privilege::Supervisor => !user || (context.sum && req.kind != AccessKind::Fetch),
            Privilege::Machine => unreachable!(),
        };
        privilege
            && match req.kind {
                AccessKind::Fetch => flags & EXEC != 0,
                AccessKind::Read => flags & READ != 0 || (context.mxr && flags & EXEC != 0),
                AccessKind::Write => flags & WRITE != 0,
            }
    }

    fn translate(self, req: TranslationRequest, context: Context, pmp: &Pmp) -> Translation {
        let physical = self.ppn << 12 | (req.virtual_address.0 & Self::mask(self.level));
        req.physical(physical, context.mode, pmp)
    }
}

#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
struct TranslationStats {
    itlb_hits: u64,
    itlb_misses: u64,
    itlb_invalidations: u64,
    dtlb_hits: u64,
    dtlb_misses: u64,
    dtlb_invalidations: u64,
    ptw_started: u64,
    ptw_pte_reads: u64,
    ptw_4k_leaves: u64,
    ptw_2m_leaves: u64,
    ptw_1g_leaves: u64,
    ptw_ad_updates: u64,
    ptw_cas_retries: u64,
    ptw_stale: u64,
    ptw_ticks: u128,
}

impl TranslationStats {
    fn validate(&self) -> Result<(), &'static str> {
        if self.ptw_ticks > u128::from(u64::MAX) {
            return Err("page table walk tick counter overflow");
        }
        Ok(())
    }
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub(crate) struct Sv39 {
    pub config: Sv39Config,
    pub satp: u64,
    pub menvcfg: u64,
    pub senvcfg: u64,
    instruction: Tlb,
    data: Tlb,
    stats: TranslationStats,
    generation: u64,
    active: usize,
}

impl Sv39 {
    pub(super) fn counters(&self) -> Result<crate::memory::Counters, String> {
        self.stats.validate()?;
        Ok(crate::memory::counters(&self.stats))
    }

    pub(super) fn checkpoint_ready(&self) -> bool {
        self.active == 0
            && Self::writable_satp(self.satp) == Some(self.satp)
            && self.menvcfg & !MENVCFG_MASK == 0
            && self.senvcfg & !SENVCFG_MASK == 0
            && self.stats.validate().is_ok()
            && self
                .instruction
                .checkpoint_ready(self.config.instruction_entries, true)
            && self.data.checkpoint_ready(self.config.data_entries, false)
    }

    pub fn new(config: Sv39Config) -> Self {
        Self {
            config,
            satp: 0,
            menvcfg: ADUE,
            senvcfg: 0,
            instruction: Tlb::default(),
            data: Tlb::default(),
            stats: TranslationStats::default(),
            generation: 0,
            active: 0,
        }
    }

    fn writable_satp(value: u64) -> Option<u64> {
        match value >> 60 {
            8 => Some(value),
            0 => Some(0),
            _ => None,
        }
    }

    pub fn set_satp(&mut self, value: u64) {
        if let Some(satp) = Self::writable_satp(value) {
            self.satp = satp;
            self.generation = self.generation.wrapping_add(1);
        }
    }

    pub fn fence(&mut self, address: Option<VirtualAddress>, asid: Option<u16>) {
        self.stats.itlb_invalidations += self.instruction.invalidate(address, asid);
        self.stats.dtlb_invalidations += self.data.invalidate(address, asid);
        self.generation = self.generation.wrapping_add(1);
    }

    pub(super) fn start(
        &mut self,
        req: TranslationRequest,
        mode: Privilege,
        status: u64,
        pmp: &Pmp,
        at: u64,
    ) -> Translation {
        let va = req.virtual_address.0;
        if !canonical(va) {
            return Translation::Fault(req.fault(FaultReason::PageFault(req.kind)));
        }
        let context = Context {
            mode,
            sum: status & super::SUM != 0,
            mxr: status & super::MXR != 0,
            asid: (self.satp >> 44) as u16,
            root: self.satp & PPN,
            update_ad: self.menvcfg & ADUE != 0,
        };
        let (tlb, hits, misses) = if req.kind == AccessKind::Fetch {
            (
                &mut self.instruction,
                &mut self.stats.itlb_hits,
                &mut self.stats.itlb_misses,
            )
        } else {
            (
                &mut self.data,
                &mut self.stats.dtlb_hits,
                &mut self.stats.dtlb_misses,
            )
        };
        if let Some(result) = tlb.lookup(req, context, pmp) {
            *hits += 1;
            return result;
        }
        if self.active >= self.config.walkers.get() {
            return Translation::Busy;
        }
        *misses += 1;
        self.active += 1;
        self.stats.ptw_started += 1;
        self.issue(Walk::new(req, context, self.generation, at), pmp, at)
    }

    fn finish(&mut self, walk: &Walk, at: u64) {
        self.active -= 1;
        self.stats.ptw_ticks += u128::from(at - walk.started);
    }

    fn issue(&mut self, walk: Walk, pmp: &Pmp, at: u64) -> Translation {
        match walk.issue(pmp, &mut self.stats) {
            Ok((address, operation)) => Translation::Walk(walk, address, operation),
            Err(fault) => {
                self.finish(&walk, at);
                Translation::Fault(fault)
            }
        }
    }

    pub fn cancel(&mut self, walk: Walk, response: Option<&ResponseResult>, at: u64) {
        if response
            .and_then(|result| walk.updated_pte(result))
            .is_some()
        {
            self.stats.ptw_ad_updates += 1;
        }
        self.finish(&walk, at);
        self.stats.ptw_stale += 1;
    }

    fn install(&mut self, walk: Walk, entry: Entry, pmp: &Pmp, at: u64) -> Translation {
        self.finish(&walk, at);
        match entry.level {
            0 => self.stats.ptw_4k_leaves += 1,
            1 => self.stats.ptw_2m_leaves += 1,
            ROOT_LEVEL => self.stats.ptw_1g_leaves += 1,
            _ => unreachable!(),
        }
        let (tlb, capacity) = if walk.request.kind == AccessKind::Fetch {
            (&mut self.instruction, self.config.instruction_entries)
        } else {
            (&mut self.data, self.config.data_entries)
        };
        tlb.install(entry, capacity);
        entry.translate(walk.request, walk.context, pmp)
    }

    pub(super) fn resume(
        &mut self,
        mut walk: Walk,
        response: &ResponseResult,
        pmp: &Pmp,
        at: u64,
    ) -> Translation {
        if walk.generation != self.generation {
            self.cancel(walk, Some(response), at);
            return Translation::Stale;
        }
        match walk.advance(response, &mut self.stats) {
            Ok(Some(entry)) => self.install(walk, entry, pmp, at),
            Ok(None) => self.issue(walk, pmp, at),
            Err(fault) => {
                self.finish(&walk, at);
                Translation::Fault(fault)
            }
        }
    }
}
