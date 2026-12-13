use super::{AccessKind, Fault, FaultReason, Privilege, pmp::Pmp};
use crate::address::{PhysicalAddress, VirtualAddress};
use crate::memory::{Operation, ResponseResult};
use std::{collections::VecDeque, num::NonZeroUsize};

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
    fn fault(self, reason: FaultReason) -> Translation {
        Translation::Fault(Fault {
            pc: self.pc,
            reason,
            address: Some(self.virtual_address.0),
        })
    }

    pub(super) fn physical(self, pa: u64, mode: Privilege, pmp: &Pmp) -> Translation {
        if pmp.permits(mode, self.kind, pa, self.size)
            && (!self.read_modify_write || pmp.permits(mode, AccessKind::Read, pa, self.size))
        {
            Translation::Physical(PhysicalAddress(pa))
        } else {
            self.fault(FaultReason::AccessFault(self.kind))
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
pub(crate) struct TranslationStats {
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
    ptw_ticks: u64,
}

#[derive(Debug)]
pub(crate) struct Walk {
    request: TranslationRequest,
    context: Context,
    generation: u64,
    started: u64,
    level: u8,
    table: u64,
    global: bool,
    compare: Option<(u64, Entry)>,
}

impl Walk {
    pub(crate) fn same_base_page(&self, address: VirtualAddress) -> bool {
        (self.request.virtual_address.0 ^ address.0) & !Entry::mask(0) == 0
    }

    fn pte_address(&self) -> u64 {
        let index = (self.request.virtual_address.0 >> (12 + 9 * self.level)) & 511;
        (self.table << 12) + index * 8
    }
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub(crate) struct Sv39 {
    pub config: Sv39Config,
    pub satp: u64,
    pub menvcfg: u64,
    pub senvcfg: u64,
    instruction: VecDeque<Entry>,
    data: VecDeque<Entry>,
    pub stats: TranslationStats,
    generation: u64,
    active: usize,
}

impl Sv39 {
    pub(super) fn checkpoint_ready(&self) -> bool {
        self.active == 0
            && self.instruction.len() <= self.config.instruction_entries.get()
            && self.data.len() <= self.config.data_entries.get()
            && self
                .instruction
                .iter()
                .chain(&self.data)
                .all(|e| e.level <= 2 && e.ppn <= PPN && e.va_base & Entry::mask(e.level) == 0)
    }

    pub fn new(config: Sv39Config) -> Self {
        Self {
            config,
            satp: 0,
            menvcfg: ADUE,
            senvcfg: 0,
            instruction: VecDeque::new(),
            data: VecDeque::new(),
            stats: TranslationStats::default(),
            generation: 0,
            active: 0,
        }
    }

    pub fn set_satp(&mut self, value: u64) {
        match value >> 60 {
            8 => self.satp = value,
            0 => self.satp = 0,
            _ => return,
        }
        self.generation = self.generation.wrapping_add(1);
    }

    pub fn fence(&mut self, address: Option<VirtualAddress>, asid: Option<u16>) {
        let keep = |entry: &Entry| {
            address.is_some_and(|va| !entry.contains(va))
                || asid.is_some_and(|tag| entry.global || entry.asid != tag)
        };
        for (tlb, count) in [
            (&mut self.instruction, &mut self.stats.itlb_invalidations),
            (&mut self.data, &mut self.stats.dtlb_invalidations),
        ] {
            let before = tlb.len();
            tlb.retain(keep);
            *count += (before - tlb.len()) as u64;
        }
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
        if ((va << 25) as i64 >> 25) as u64 != va {
            return req.fault(FaultReason::PageFault(req.kind));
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
        if let Some(index) = tlb
            .iter()
            .rposition(|e| (e.global || e.asid == context.asid) && e.contains(req.virtual_address))
        {
            let entry = tlb[index];
            if index + 1 != tlb.len() {
                tlb.remove(index);
                tlb.push_back(entry);
            }
            if !entry.allowed(req, context) {
                *hits += 1;
                return req.fault(FaultReason::PageFault(req.kind));
            }
            if req.kind != AccessKind::Write || u64::from(entry.flags) & DIRTY != 0 {
                *hits += 1;
                return entry.translate(req, context, pmp);
            }
        }
        if self.active >= self.config.walkers.get() {
            return Translation::Busy;
        }
        *misses += 1;
        self.active += 1;
        self.stats.ptw_started += 1;
        self.issue(
            Walk {
                request: req,
                context,
                generation: self.generation,
                started: at,
                level: 2,
                table: context.root,
                global: false,
                compare: None,
            },
            pmp,
            at,
        )
    }

    fn finish(&mut self, walk: &Walk, at: u64) {
        self.active -= 1;
        self.stats.ptw_ticks += at - walk.started;
    }

    fn issue(&mut self, walk: Walk, pmp: &Pmp, at: u64) -> Translation {
        let address = walk.pte_address();
        let write = walk.compare.is_some();
        if !pmp.permits(Privilege::Supervisor, AccessKind::Read, address, 8)
            || (write && !pmp.permits(Privilege::Supervisor, AccessKind::Write, address, 8))
        {
            self.finish(&walk, at);
            return walk
                .request
                .fault(FaultReason::AccessFault(walk.request.kind));
        }
        let operation = if let Some((expected, entry)) = walk.compare {
            Operation::CompareExchange {
                expected,
                replacement: expected | u64::from(entry.flags),
            }
        } else {
            self.stats.ptw_pte_reads += 1;
            Operation::PageTableRead
        };
        Translation::Walk(walk, PhysicalAddress(address), operation)
    }

    pub fn cancel(&mut self, walk: Walk, response: Option<&ResponseResult>, at: u64) {
        if let (Some((expected, _)), Some(ResponseResult::ReadData(observed))) =
            (walk.compare, response)
            && observed.as_slice() == expected.to_le_bytes()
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
            2 => self.stats.ptw_1g_leaves += 1,
            _ => unreachable!(),
        }
        let (tlb, capacity) = if walk.request.kind == AccessKind::Fetch {
            (&mut self.instruction, self.config.instruction_entries)
        } else {
            (&mut self.data, self.config.data_entries)
        };
        tlb.retain(|e| {
            !((e.global || entry.global || e.asid == entry.asid)
                && e.contains(walk.request.virtual_address))
        });
        if tlb.len() >= capacity.get() {
            tlb.pop_front();
        }
        tlb.push_back(entry);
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
        let bytes = match response {
            ResponseResult::ReadData(data) => data.as_slice().try_into().ok(),
            _ => None,
        };
        let Some(value) = bytes.map(u64::from_le_bytes) else {
            self.finish(&walk, at);
            return walk
                .request
                .fault(FaultReason::AccessFault(walk.request.kind));
        };
        if let Some((expected, entry)) = walk.compare.take() {
            if value == expected {
                self.stats.ptw_ad_updates += 1;
                return self.install(walk, entry, pmp, at);
            }
            self.stats.ptw_cas_retries += 1;
            walk.level = 2;
            walk.table = walk.context.root;
            walk.global = false;
            return self.issue(walk, pmp, at);
        }
        let pointer = value & (READ | EXEC) == 0;
        let ppn = (value >> 10) & PPN;
        let invalid = value & VALID == 0
            || value >> 54 != 0
            || value & (WRITE | READ) == WRITE
            || (pointer && (walk.level == 0 || value & (USER | ACCESSED | DIRTY) != 0))
            || (!pointer && ppn & ((1 << (9 * walk.level)) - 1) != 0);
        if invalid {
            self.finish(&walk, at);
            return walk
                .request
                .fault(FaultReason::PageFault(walk.request.kind));
        }
        walk.global |= value & GLOBAL != 0;
        if pointer {
            walk.level -= 1;
            walk.table = ppn;
            return self.issue(walk, pmp, at);
        }
        let mut entry = Entry {
            va_base: walk.request.virtual_address.0 & !Entry::mask(walk.level),
            ppn,
            level: walk.level,
            flags: value as u8,
            asid: walk.context.asid,
            global: walk.global,
        };
        if !entry.allowed(walk.request, walk.context) {
            self.finish(&walk, at);
            return walk
                .request
                .fault(FaultReason::PageFault(walk.request.kind));
        }
        let ad = ACCESSED
            | if walk.request.kind == AccessKind::Write {
                DIRTY
            } else {
                0
            };
        if value & ad != ad {
            if !walk.context.update_ad {
                self.finish(&walk, at);
                return walk
                    .request
                    .fault(FaultReason::PageFault(walk.request.kind));
            }
            entry.flags |= ad as u8;
            walk.compare = Some((value, entry));
            return self.issue(walk, pmp, at);
        }
        self.install(walk, entry, pmp, at)
    }
}
