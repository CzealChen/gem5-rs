use std::collections::BTreeMap;

#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
struct SsitEntry {
    pc: u64,
    ssid: usize,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct StoreSet {
    ssit: Vec<Vec<Option<SsitEntry>>>,
    ssit_replacement: Vec<usize>,
    lfst: Vec<Option<u64>>,
    pending: BTreeMap<u64, usize>,
    mem_ops: u64,
    clear_period: u64,
}

impl StoreSet {
    pub(crate) fn new(
        lfst_entries: usize,
        ssit_entries: usize,
        ssit_assoc: usize,
        clear_period: usize,
    ) -> Self {
        let sets = ssit_entries / ssit_assoc;
        Self {
            ssit: vec![vec![None; ssit_assoc]; sets],
            ssit_replacement: vec![0; sets],
            lfst: vec![None; lfst_entries],
            pending: BTreeMap::new(),
            mem_ops: 0,
            clear_period: clear_period as u64,
        }
    }

    fn ssit_index(&self, pc: u64) -> usize {
        ((pc >> 2) as usize) % self.ssit.len()
    }

    fn calc_ssid(&self, pc: u64) -> usize {
        ((pc ^ (pc >> 10)) as usize) % self.lfst.len()
    }

    fn lookup_ssit(&self, pc: u64) -> Option<usize> {
        self.ssit[self.ssit_index(pc)]
            .iter()
            .flatten()
            .find(|entry| entry.pc == pc)
            .map(|entry| entry.ssid)
    }

    fn insert_ssit(&mut self, pc: u64, ssid: usize) {
        let index = self.ssit_index(pc);
        let set = &mut self.ssit[index];
        if let Some(entry) = set.iter_mut().flatten().find(|entry| entry.pc == pc) {
            entry.ssid = ssid;
            return;
        }
        if let Some(slot) = set.iter_mut().find(|entry| entry.is_none()) {
            *slot = Some(SsitEntry { pc, ssid });
            return;
        }
        let victim = self.ssit_replacement[index] % set.len();
        self.ssit_replacement[index] = (victim + 1) % set.len();
        self.ssit[index][victim] = Some(SsitEntry { pc, ssid });
    }

    fn check_clear(&mut self) {
        self.mem_ops += 1;
        if self.mem_ops > self.clear_period {
            for set in &mut self.ssit {
                set.fill(None);
            }
            self.ssit_replacement.fill(0);
            self.lfst.fill(None);
            self.pending.clear();
            self.mem_ops = 0;
        }
    }

    pub(crate) fn dispatch(&mut self, pc: u64, seq: u64, is_store: bool) -> Option<u64> {
        let dependency = self.lookup_ssit(pc).and_then(|ssid| self.lfst[ssid]);
        if is_store {
            self.check_clear();
            if let Some(ssid) = self.lookup_ssit(pc) {
                self.lfst[ssid] = Some(seq);
                self.pending.insert(seq, ssid);
            }
        }
        dependency
    }

    pub(crate) fn issued_store(&mut self, pc: u64, seq: u64) {
        if let Some(ssid) = self.lookup_ssit(pc)
            && self.lfst[ssid] == Some(seq)
        {
            self.lfst[ssid] = None;
        }
        self.pending.remove(&seq);
    }

    pub(crate) fn violation(&mut self, store_pc: u64, load_pc: u64) {
        let store_ssid = self.lookup_ssit(store_pc);
        let load_ssid = self.lookup_ssit(load_pc);
        match (store_ssid, load_ssid) {
            (None, None) => {
                let ssid = self.calc_ssid(load_pc);
                self.insert_ssit(store_pc, ssid);
                self.insert_ssit(load_pc, ssid);
            }
            (Some(ssid), None) => self.insert_ssit(load_pc, ssid),
            (None, Some(ssid)) => self.insert_ssit(store_pc, ssid),
            (Some(store_ssid), Some(load_ssid)) => {
                let ssid = store_ssid.min(load_ssid);
                self.insert_ssit(store_pc, ssid);
                self.insert_ssit(load_pc, ssid);
            }
        }
    }

    pub(crate) fn squash(&mut self, seq: u64, include: bool) {
        let removed: Vec<u64> = self
            .pending
            .keys()
            .copied()
            .filter(|&store| if include { store >= seq } else { store > seq })
            .collect();
        for store in removed {
            if let Some(ssid) = self.pending.remove(&store)
                && self.lfst[ssid] == Some(store)
            {
                self.lfst[ssid] = None;
            }
        }
    }

    pub(crate) fn clear_inflight(&mut self) {
        for (store, ssid) in std::mem::take(&mut self.pending) {
            if self.lfst[ssid] == Some(store) {
                self.lfst[ssid] = None;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn default_sets() -> StoreSet {
        StoreSet::new(1024, 1024, 1, 250_000)
    }

    #[test]
    fn violation_links_store_and_load_then_store_updates_lfst() {
        let mut sets = default_sets();
        sets.violation(0x100, 0x200);
        assert_eq!(sets.dispatch(0x100, 7, true), None);
        assert_eq!(sets.dispatch(0x200, 8, false), Some(7));
        sets.issued_store(0x100, 7);
        assert_eq!(sets.dispatch(0x200, 9, false), None);
    }

    #[test]
    fn squash_invalidates_pending_last_fetched_store() {
        let mut sets = default_sets();
        sets.violation(0x100, 0x200);
        assert_eq!(sets.dispatch(0x100, 7, true), None);
        sets.squash(7, true);
        assert_eq!(sets.dispatch(0x200, 8, false), None);
        sets.dispatch(0x100, 9, true);
        sets.clear_inflight();
        assert_eq!(sets.dispatch(0x200, 10, false), None);
    }

    #[test]
    fn associative_ssit_keeps_multiple_pc_entries() {
        let mut sets = StoreSet::new(1024, 8, 2, 250_000);
        sets.violation(0x100, 0x104);
        sets.violation(0x110, 0x114);
        assert!(sets.lookup_ssit(0x100).is_some());
        assert!(sets.lookup_ssit(0x104).is_some());
        assert!(sets.lookup_ssit(0x110).is_some());
        assert!(sets.lookup_ssit(0x114).is_some());
        assert_ne!(sets.lookup_ssit(0x100), sets.lookup_ssit(0x110));
    }
}
