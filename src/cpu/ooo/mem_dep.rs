use super::{MemoryKind, StoreSet};

use std::collections::{BTreeMap, BTreeSet};

pub(super) struct MemDepUnit {
    predictor: StoreSet,
    dependents: BTreeMap<u64, Vec<u64>>,
    waiting: BTreeSet<u64>,
    barriers: BTreeSet<u64>,
}

impl MemDepUnit {
    pub(super) fn new(predictor: StoreSet) -> Self {
        Self {
            predictor,
            dependents: BTreeMap::new(),
            waiting: BTreeSet::new(),
            barriers: BTreeSet::new(),
        }
    }

    pub(super) fn drained(&self) -> bool {
        self.dependents.is_empty()
            && self.barriers.is_empty()
            && self.waiting.is_empty()
            && self.predictor.drained()
    }

    pub(super) fn predictor(&self) -> &StoreSet {
        &self.predictor
    }

    pub(super) fn insert_barrier(&mut self, seq: u64) {
        self.barriers.insert(seq);
    }

    pub(super) fn waiting_for_barrier(&self, seq: u64) -> bool {
        self.barriers.first().is_some_and(|&barrier| barrier < seq)
    }

    pub(super) fn retire(&mut self, seq: u64) {
        self.barriers.remove(&seq);
    }

    pub(super) fn squash(&mut self, discarded: &std::ops::Range<u64>) {
        self.predictor.squash(discarded);
        self.barriers.retain(|seq| !discarded.contains(seq));
        self.dependents.retain(|seq, consumers| {
            if discarded.contains(seq) {
                for consumer in consumers {
                    self.waiting.remove(consumer);
                }
                return false;
            }
            consumers.retain(|id| !discarded.contains(id));
            true
        });
        self.waiting.retain(|seq| !discarded.contains(seq));
    }

    pub(super) fn clear_inflight(&mut self) {
        self.predictor.clear_inflight();
        self.barriers.clear();
        self.dependents.clear();
        self.waiting.clear();
    }

    pub(super) fn violation(&mut self, store_pc: u64, load_pc: u64, at: u64) {
        self.predictor.violation(store_pc, load_pc, at);
    }

    pub(super) fn dispatch(&mut self, pc: u64, seq: u64, kind: MemoryKind) -> bool {
        let predicted = self
            .predictor
            .dispatch(pc, seq, kind.queue() == MemoryKind::Store);
        if kind == MemoryKind::Store {
            self.dependents.insert(seq, Vec::new());
        }
        if matches!(kind, MemoryKind::Load | MemoryKind::Store)
            && let Some(consumers) = predicted
                .filter(|&store| store < seq)
                .and_then(|store| self.dependents.get_mut(&store))
        {
            consumers.push(seq);
            self.waiting.insert(seq);
            return true;
        }
        false
    }

    pub(super) fn waiting_for_store(&self, seq: u64) -> bool {
        self.waiting.contains(&seq)
    }

    pub(super) fn issued_store(&mut self, seq: u64) {
        self.predictor.issued_store(seq);
        self.resolve_store(seq);
    }

    pub(super) fn resolve_store(&mut self, seq: u64) {
        if let Some(consumers) = self.dependents.remove(&seq) {
            for consumer in consumers {
                self.waiting.remove(&consumer);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn squash_releases_only_discarded_barriers_and_dependencies() {
        let mut dep = MemDepUnit::new(StoreSet::new(1024, 1024, 1, 250_000));
        dep.violation(0x100, 0x200, 1);
        dep.dispatch(0x100, 1, MemoryKind::Store);
        dep.dispatch(0x200, 2, MemoryKind::Load);
        dep.insert_barrier(3);
        dep.insert_barrier(5);
        assert!(!dep.waiting_for_barrier(3));
        assert!(dep.waiting_for_barrier(5));
        dep.retire(3);
        assert!(!dep.waiting_for_barrier(5));
        assert!(dep.waiting_for_barrier(6));
        dep.dispatch(0x100, 6, MemoryKind::Store);
        dep.squash(&(5..7));
        assert!(!dep.waiting_for_barrier(7));
        assert!(!dep.waiting_for_store(6));
        assert!(dep.waiting_for_store(2));
        assert!(!dep.dispatch(0x200, 7, MemoryKind::Load));
    }

    #[test]
    fn predicted_chain_wakes_one_store_at_a_time_across_retries() {
        let mut dep = MemDepUnit::new(StoreSet::new(1024, 1024, 1, 250_000));
        dep.violation(0x100, 0x200, 1);
        assert!(!dep.dispatch(0x100, 1, MemoryKind::Store));
        assert!(dep.dispatch(0x100, 2, MemoryKind::Store));
        assert!(dep.dispatch(0x200, 3, MemoryKind::Load));
        assert!(dep.waiting_for_store(2));
        dep.issued_store(1);
        assert!(!dep.waiting_for_store(2));
        assert!(dep.waiting_for_store(3));
        assert!(dep.dispatch(0x200, 4, MemoryKind::Load));
        dep.issued_store(2);
        assert!(!dep.waiting_for_store(3));
        assert!(!dep.waiting_for_store(4));
    }
}
