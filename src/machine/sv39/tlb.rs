use super::*;
use std::collections::VecDeque;

#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
#[serde(transparent)]
pub(super) struct Tlb(VecDeque<Entry>);

impl Tlb {
    pub(super) fn checkpoint_ready(&self, capacity: NonZeroUsize, instruction: bool) -> bool {
        self.0.len() <= capacity.get()
            && self
                .0
                .iter()
                .all(|e| e.checkpoint_ready() && (!instruction || u64::from(e.flags) & EXEC != 0))
    }

    pub(super) fn invalidate(&mut self, address: Option<VirtualAddress>, asid: Option<u16>) -> u64 {
        let before = self.0.len();
        self.0.retain(|entry| {
            address.is_some_and(|va| !entry.contains(va))
                || asid.is_some_and(|tag| entry.global || entry.asid != tag)
        });
        (before - self.0.len()) as u64
    }

    pub(super) fn lookup(
        &mut self,
        req: TranslationRequest,
        context: Context,
        pmp: &Pmp,
    ) -> Option<Translation> {
        let index = self.0.iter().rposition(|e| {
            (e.global || e.asid == context.asid) && e.contains(req.virtual_address)
        })?;
        let entry = self.0[index];
        if index + 1 != self.0.len() {
            self.0.remove(index);
            self.0.push_back(entry);
        }
        if !entry.allowed(req, context) {
            return Some(Translation::Fault(
                req.fault(FaultReason::PageFault(req.kind)),
            ));
        }
        if req.kind == AccessKind::Write && u64::from(entry.flags) & DIRTY == 0 {
            return None;
        }
        Some(entry.translate(req, context, pmp))
    }

    pub(super) fn install(&mut self, entry: Entry, capacity: NonZeroUsize) {
        self.0.retain(|old| {
            let same_space = old.global || entry.global || old.asid == entry.asid;
            let mask = Entry::mask(old.level.max(entry.level));
            !same_space || (old.va_base ^ entry.va_base) & !mask != 0
        });
        if self.0.len() >= capacity.get() {
            self.0.pop_front();
        }
        self.0.push_back(entry);
    }
}
