use super::*;

#[derive(Debug)]
pub(crate) struct Walk {
    pub(super) request: TranslationRequest,
    pub(super) context: Context,
    pub(super) generation: u64,
    pub(super) started: u64,
    level: u8,
    table: u64,
    global: bool,
    compare: Option<(u64, Entry)>,
}

impl Walk {
    pub(crate) fn updated_pte(&self, response: &ResponseResult) -> Option<PhysicalAddress> {
        let (expected, _) = self.compare?;
        match response {
            ResponseResult::ReadData(observed) if observed.as_slice() == expected.to_le_bytes() => {
                Some(PhysicalAddress(self.pte_address()))
            }
            _ => None,
        }
    }

    pub(crate) fn same_base_page(&self, address: VirtualAddress) -> bool {
        (self.request.virtual_address.0 ^ address.0) & !Entry::mask(0) == 0
    }

    fn pte_address(&self) -> u64 {
        let index = (self.request.virtual_address.0 >> (12 + 9 * self.level)) & 511;
        (self.table << 12) + index * 8
    }

    pub(super) fn new(
        request: TranslationRequest,
        context: Context,
        generation: u64,
        started: u64,
    ) -> Self {
        Self {
            request,
            context,
            generation,
            started,
            level: ROOT_LEVEL,
            table: context.root,
            global: false,
            compare: None,
        }
    }

    pub(super) fn issue(
        &self,
        pmp: &Pmp,
        stats: &mut TranslationStats,
    ) -> Result<(PhysicalAddress, Operation), Fault> {
        let address = self.pte_address();
        let write = self.compare.is_some();
        if !pmp.permits(Privilege::Supervisor, AccessKind::Read, address, 8)
            || (write && !pmp.permits(Privilege::Supervisor, AccessKind::Write, address, 8))
        {
            return Err(self
                .request
                .fault(FaultReason::AccessFault(self.request.kind)));
        }
        let operation = if let Some((expected, entry)) = self.compare {
            Operation::CompareExchange {
                expected,
                replacement: expected | u64::from(entry.flags),
            }
        } else {
            stats.ptw_pte_reads += 1;
            Operation::PageTableRead
        };
        Ok((PhysicalAddress(address), operation))
    }

    pub(super) fn advance(
        &mut self,
        response: &ResponseResult,
        stats: &mut TranslationStats,
    ) -> Result<Option<Entry>, Fault> {
        let req = self.request;
        let page_fault = || req.fault(FaultReason::PageFault(req.kind));
        let (response, _) = crate::riscv::Response::from_memory(response);
        let value =
            u64::from_le_bytes(response.read_exact(req.pc, req.virtual_address.0, req.kind)?);
        if let Some((expected, entry)) = self.compare.take() {
            if value == expected {
                stats.ptw_ad_updates += 1;
                return Ok(Some(entry));
            }
            stats.ptw_cas_retries += 1;
            self.level = ROOT_LEVEL;
            self.table = self.context.root;
            self.global = false;
            return Ok(None);
        }
        let pointer = value & (READ | EXEC) == 0;
        let ppn = (value >> 10) & PPN;
        let invalid = value >> 54 != 0
            || (pointer
                && (self.level == 0 || value & (VALID | WRITE | USER | ACCESSED | DIRTY) != VALID));
        if invalid {
            return Err(page_fault());
        }
        self.global |= value & GLOBAL != 0;
        if pointer {
            self.level -= 1;
            self.table = ppn;
            return Ok(None);
        }
        let mut entry = Entry {
            va_base: self.request.virtual_address.0 & !Entry::mask(self.level),
            ppn,
            level: self.level,
            flags: value as u8,
            asid: self.context.asid,
            global: self.global,
        };
        if !entry.valid_leaf() || !entry.allowed(self.request, self.context) {
            return Err(page_fault());
        }
        let ad = ACCESSED
            | if self.request.kind == AccessKind::Write {
                DIRTY
            } else {
                0
            };
        if value & ad != ad {
            if !self.context.update_ad {
                return Err(page_fault());
            }
            entry.flags |= ad as u8;
            self.compare = Some((value, entry));
            return Ok(None);
        }

        Ok(Some(entry))
    }
}
