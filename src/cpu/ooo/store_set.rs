use std::collections::BTreeMap;

#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
struct SsitEntry {
    pc: u64,
    ssid: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    inserted_at: Option<u64>,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct StoreSet {
    ssit: Vec<Vec<Option<SsitEntry>>>,
    #[serde(rename = "ssit_replacement")]
    legacy_victim: Vec<usize>,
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
            legacy_victim: vec![0; sets],
            lfst: vec![None; lfst_entries],
            pending: BTreeMap::new(),
            mem_ops: 0,
            clear_period: clear_period as u64,
        }
    }

    pub(super) fn restore_drained(
        &mut self,
        config: &super::OutOfOrderConfig,
    ) -> Result<(), String> {
        let ways = config.ssit_assoc.get();
        if self.lfst.len() != config.lfst_entries.get()
            || self.ssit.len() != config.ssit_entries.get() / ways
            || self.legacy_victim.len() != self.ssit.len()
            || self.legacy_victim.iter().any(|&way| way >= ways)
            || self.clear_period != config.store_set_clear_period.get() as u64
            || self.mem_ops > self.clear_period
            || !self.pending.is_empty()
            || self.ssit.iter().enumerate().any(|(index, set)| {
                set.len() != ways
                    || set.iter().flatten().any(|entry| {
                        entry.ssid >= self.lfst.len() || self.ssit_index(entry.pc) != index
                    })
            })
        {
            return Err("invalid drained Store Set checkpoint".into());
        }
        self.lfst.fill(None);
        Ok(())
    }

    pub(super) fn drained(&self) -> bool {
        self.pending.is_empty() && self.lfst.iter().all(Option::is_none)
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
            .find(|entry| entry.pc >> 2 == pc >> 2)
            .map(|entry| entry.ssid)
    }

    fn insert_ssit(&mut self, pc: u64, ssid: usize, at: u64) {
        let index = self.ssit_index(pc);
        let set = &mut self.ssit[index];
        if let Some(entry) = set
            .iter_mut()
            .flatten()
            .find(|entry| entry.pc >> 2 == pc >> 2)
        {
            entry.ssid = ssid;
            return;
        }
        let oldest = self.legacy_victim[index];
        let victim = set
            .iter()
            .enumerate()
            .min_by_key(|&(way, entry)| {
                entry.map(|entry| match entry.inserted_at {
                    Some(tick) => (Some(tick), way),
                    None => (None, way.wrapping_sub(oldest) % set.len()),
                })
            })
            .expect("nonempty SSIT set")
            .0;
        set[victim] = Some(SsitEntry {
            pc,
            ssid,
            inserted_at: (set.len() > 1).then_some(at),
        });
    }

    fn check_clear(&mut self) {
        self.mem_ops += 1;
        if self.mem_ops > self.clear_period {
            for set in &mut self.ssit {
                set.fill(None);
            }
            self.legacy_victim.fill(0);
            self.clear_inflight();
            self.mem_ops = 0;
        }
    }

    pub(crate) fn dispatch(&mut self, pc: u64, seq: u64, is_store: bool) -> Option<u64> {
        let ssid = self.lookup_ssit(pc);
        let dependency = ssid.and_then(|id| self.lfst[id]);
        if is_store {
            self.check_clear();
            if let Some(ssid) = ssid {
                self.lfst[ssid] = Some(seq);
                self.pending.insert(seq, ssid);
            }
        }
        dependency
    }

    pub(crate) fn issued_store(&mut self, seq: u64) {
        if let Some(ssid) = self.pending.remove(&seq)
            && self.lfst[ssid] == Some(seq)
        {
            self.lfst[ssid] = None;
        }
    }

    pub(crate) fn violation(&mut self, store_pc: u64, load_pc: u64, at: u64) {
        let store_ssid = self.lookup_ssit(store_pc);
        let load_ssid = self.lookup_ssit(load_pc);
        match (store_ssid, load_ssid) {
            (None, None) => {
                let ssid = self.calc_ssid(load_pc);
                self.insert_ssit(load_pc, ssid, at);
                self.insert_ssit(store_pc, ssid, at);
            }
            (Some(ssid), None) => self.insert_ssit(load_pc, ssid, at),
            (None, Some(ssid)) => self.insert_ssit(store_pc, ssid, at),
            (Some(store_ssid), Some(load_ssid)) => {
                let ssid = store_ssid.min(load_ssid);
                self.insert_ssit(store_pc, ssid, at);
                self.insert_ssit(load_pc, ssid, at);
            }
        }
    }

    pub(crate) fn squash(&mut self, discarded: &std::ops::Range<u64>) {
        let removed: Vec<u64> = self
            .pending
            .keys()
            .copied()
            .filter(|store| discarded.contains(store))
            .collect();
        for store in removed {
            self.issued_store(store);
        }
    }

    pub(crate) fn clear_inflight(&mut self) {
        self.pending.clear();
        self.lfst.fill(None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn default_sets() -> StoreSet {
        StoreSet::new(1024, 1024, 1, 250_000)
    }

    #[test]
    fn direct_mapped_collision_keeps_the_store_for_later_training() {
        let mut sets = StoreSet::new(1024, 4, 1, 250_000);
        sets.violation(0x100, 0x110, 1);
        sets.dispatch(0x100, 7, true);
        sets.violation(0x100, 0x104, 1);
        assert_eq!(sets.dispatch(0x104, 8, false), Some(7));
    }

    #[test]
    fn expiring_store_uses_the_pre_clear_ssid_for_its_lfst_update() {
        let mut sets = StoreSet::new(1024, 1024, 1, 1);
        sets.violation(0x100, 0x200, 1);
        sets.dispatch(0x100, 1, true);
        sets.dispatch(0x200, 2, false);
        assert_eq!(sets.dispatch(0x100, 3, true), Some(1));
        assert_eq!(sets.dispatch(0x200, 4, false), None);
        sets.violation(0x100, 0x200, 1);
        assert_eq!(sets.dispatch(0x200, 5, false), Some(3));
    }

    #[test]
    fn issuing_after_table_expiry_clears_the_original_dependency() {
        let mut sets = StoreSet::new(1024, 1024, 1, 1);
        sets.violation(0x100, 0x200, 1);
        for seq in [1, 3] {
            sets.dispatch(0x100, seq, true);
            sets.issued_store(seq);
        }
        sets.violation(0x100, 0x200, 2);
        assert_eq!(sets.dispatch(0x200, 4, false), None);
    }

    #[test]
    fn ssit_matches_the_four_byte_instruction_slot() {
        let mut sets = default_sets();
        sets.violation(0x100, 0x200, 1);
        sets.dispatch(0x102, 7, true);
        assert_eq!(sets.dispatch(0x202, 8, false), Some(7));
    }

    #[test]
    fn equal_age_ssit_victims_prefer_the_first_way_after_wraparound() {
        let mut sets = StoreSet::new(1024, 8, 2, 250_000);
        sets.violation(0x100, 0x104, 1);
        sets.violation(0x120, 0x110, 2);
        sets.violation(0x108, 0x110, 3);
        sets.violation(0x130, 0x104, 4);
        sets.dispatch(0x108, 7, true);
        assert_eq!(sets.dispatch(0x110, 8, false), Some(7));
    }

    #[test]
    fn restored_ssit_preserves_the_legacy_next_victim() {
        let mut sets: StoreSet = serde_json::from_value(serde_json::json!({
            "ssit": [
                [{"pc": 0, "ssid": 0}, {"pc": 8, "ssid": 1}],
                [{"pc": 4, "ssid": 0}, null]
            ],
            "ssit_replacement": [1, 0],
            "lfst": [null, null],
            "pending": {},
            "mem_ops": 0,
            "clear_period": 250000
        }))
        .unwrap();
        sets.violation(16, 4, 10);
        sets.dispatch(0, 7, true);
        assert_eq!(sets.dispatch(4, 8, false), Some(7));
        let snapshot = serde_json::to_value(&sets).unwrap();
        let mut restored: StoreSet = serde_json::from_value(snapshot).unwrap();
        restored.violation(24, 4, 11);
        restored.dispatch(16, 9, true);
        assert_eq!(restored.dispatch(4, 10, false), Some(9));
    }

    #[test]
    fn violation_links_store_and_load_then_store_updates_lfst() {
        let mut sets = default_sets();
        sets.violation(0x100, 0x200, 1);
        assert_eq!(sets.dispatch(0x100, 7, true), None);
        assert_eq!(sets.dispatch(0x200, 8, false), Some(7));
        sets.issued_store(7);
        assert_eq!(sets.dispatch(0x200, 9, false), None);
    }

    #[test]
    fn squash_invalidates_pending_last_fetched_store() {
        let mut sets = default_sets();
        sets.violation(0x100, 0x200, 1);
        assert_eq!(sets.dispatch(0x100, 7, true), None);
        sets.squash(&(7..u64::MAX));
        assert_eq!(sets.dispatch(0x200, 8, false), None);
        sets.dispatch(0x100, 9, true);
        sets.clear_inflight();
        assert_eq!(sets.dispatch(0x200, 10, false), None);
    }

    #[test]
    fn associative_ssit_keeps_multiple_pc_entries() {
        let mut sets = StoreSet::new(1024, 8, 2, 250_000);
        sets.violation(0x100, 0x104, 1);
        sets.violation(0x110, 0x114, 1);
        assert!(sets.lookup_ssit(0x100).is_some());
        assert!(sets.lookup_ssit(0x104).is_some());
        assert!(sets.lookup_ssit(0x110).is_some());
        assert!(sets.lookup_ssit(0x114).is_some());
        assert_ne!(sets.lookup_ssit(0x100), sets.lookup_ssit(0x110));
    }
}
