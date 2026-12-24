use std::collections::BTreeMap;
use std::ops::Bound;

use crate::address::PhysicalAddress;
use crate::cpu::stores::{self, Stores};
use crate::machine::Walk;
use crate::riscv::Fault;

#[derive(Clone)]
pub(crate) struct StoreData {
    pub physical: PhysicalAddress,
    pub data: Vec<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MemoryKind {
    Load,
    Store,
    Atomic,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum IssueStatus {
    Pending,
    Scheduled,
    InFlight,
    Complete,
}

#[derive(Clone)]
struct IssueState {
    pc: u64,
    word: u32,
    sources: [Option<usize>; 2],
    walking: bool,
    translation: Option<Result<PhysicalAddress, Fault>>,
    status: IssueStatus,
}

#[derive(Clone)]
pub(crate) struct MemoryIssue {
    pub pc: u64,
    pub word: u32,
    pub kind: MemoryKind,
    pub sources: [Option<usize>; 2],
    pub translation: Option<Result<PhysicalAddress, Fault>>,
}

#[derive(Clone, Copy)]
enum LoadState {
    Unknown,
    Partial(PhysicalAddress, usize),
    Accessed(PhysicalAddress, usize),
    Resolved,
}

struct LoadEntry {
    issue: IssueState,
    state: LoadState,
    dependency: Option<u64>,
}

struct StoreEntry {
    issue: IssueState,
    ordered: bool,
    data: Option<StoreData>,
    dependency: Option<u64>,
}

struct AtomicEntry {
    issue: IssueState,
}

pub(crate) struct DataWalk {
    pub seq: u64,
    pub walk: Walk,
}

pub(crate) struct SquashedMemory {
    pub sources: [Option<usize>; 2],
    pub unissued: bool,
}

pub(crate) struct Lsq {
    load_limit: usize,
    store_limit: usize,
    loads: BTreeMap<u64, LoadEntry>,
    stores: BTreeMap<u64, StoreEntry>,
    atomics: BTreeMap<u64, AtomicEntry>,
    walks: BTreeMap<u64, DataWalk>,
}

impl Lsq {
    pub(crate) fn new(load_limit: usize, store_limit: usize) -> Self {
        Self {
            load_limit,
            store_limit,
            loads: BTreeMap::new(),
            stores: BTreeMap::new(),
            atomics: BTreeMap::new(),
            walks: BTreeMap::new(),
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.loads.is_empty() && self.stores.is_empty() && self.atomics.is_empty()
    }

    pub(crate) fn walk_count(&self) -> usize {
        self.walks.len()
    }

    pub(crate) fn len_loads(&self) -> usize {
        self.loads.len()
    }

    pub(crate) fn len_stores(&self) -> usize {
        self.stores.len()
    }

    pub(crate) fn can_allocate_load(&self) -> bool {
        self.loads.len() < self.load_limit
    }

    pub(crate) fn can_allocate_store(&self) -> bool {
        self.stores.len() < self.store_limit
    }

    pub(crate) fn allocate_load(
        &mut self,
        seq: u64,
        pc: u64,
        word: u32,
        sources: [Option<usize>; 2],
        dependency: Option<u64>,
    ) {
        debug_assert!(self.can_allocate_load());
        self.loads.insert(
            seq,
            LoadEntry {
                issue: IssueState {
                    pc,
                    word,
                    sources,
                    walking: false,
                    translation: None,
                    status: IssueStatus::Pending,
                },
                state: LoadState::Unknown,
                dependency,
            },
        );
    }

    pub(crate) fn allocate_store(
        &mut self,
        seq: u64,
        pc: u64,
        word: u32,
        sources: [Option<usize>; 2],
        dependency: Option<u64>,
    ) {
        debug_assert!(self.can_allocate_store());
        self.stores.insert(
            seq,
            StoreEntry {
                issue: IssueState {
                    pc,
                    word,
                    sources,
                    walking: false,
                    translation: None,
                    status: IssueStatus::Pending,
                },
                ordered: false,
                data: None,
                dependency,
            },
        );
    }

    pub(crate) fn allocate_atomic(
        &mut self,
        seq: u64,
        pc: u64,
        word: u32,
        sources: [Option<usize>; 2],
    ) {
        self.atomics.insert(
            seq,
            AtomicEntry {
                issue: IssueState {
                    pc,
                    word,
                    sources,
                    walking: false,
                    translation: None,
                    status: IssueStatus::Pending,
                },
            },
        );
    }

    fn issue_entry(&self, seq: u64) -> Option<&IssueState> {
        if let Some(entry) = self.loads.get(&seq) {
            return Some(&entry.issue);
        }
        if let Some(entry) = self.stores.get(&seq) {
            return Some(&entry.issue);
        }
        self.atomics.get(&seq).map(|entry| &entry.issue)
    }

    fn issue_entry_mut(&mut self, seq: u64) -> Option<&mut IssueState> {
        if let Some(entry) = self.loads.get_mut(&seq) {
            return Some(&mut entry.issue);
        }
        if let Some(entry) = self.stores.get_mut(&seq) {
            return Some(&mut entry.issue);
        }
        self.atomics.get_mut(&seq).map(|entry| &mut entry.issue)
    }

    pub(crate) fn next_ready_after(&self, after: Option<u64>, phys_ready: &[bool]) -> Option<u64> {
        let mut best: Option<u64> = None;
        let loads = self.loads.iter().map(|(&seq, entry)| (seq, &entry.issue));
        let stores = self.stores.iter().map(|(&seq, entry)| (seq, &entry.issue));
        let atomics = self.atomics.iter().map(|(&seq, entry)| (seq, &entry.issue));
        for (entry_seq, issue) in loads.chain(stores).chain(atomics) {
            if after.is_some_and(|after| entry_seq <= after)
                || issue.status != IssueStatus::Pending
                || issue.walking
            {
                continue;
            }
            let ready = issue
                .sources
                .iter()
                .all(|source| source.is_none_or(|phys| phys_ready[phys]));
            if ready && best.is_none_or(|best_seq| entry_seq < best_seq) {
                best = Some(entry_seq);
            }
        }
        best
    }

    pub(crate) fn issue(&self, seq: u64) -> Option<MemoryIssue> {
        let (kind, issue) = if let Some(entry) = self.loads.get(&seq) {
            (MemoryKind::Load, &entry.issue)
        } else if let Some(entry) = self.stores.get(&seq) {
            (MemoryKind::Store, &entry.issue)
        } else {
            (MemoryKind::Atomic, &self.atomics.get(&seq)?.issue)
        };
        Some(MemoryIssue {
            pc: issue.pc,
            word: issue.word,
            kind,
            sources: issue.sources,
            translation: issue.translation,
        })
    }

    fn issue_states(&self) -> impl Iterator<Item = &IssueState> {
        self.loads
            .values()
            .map(|entry| &entry.issue)
            .chain(self.stores.values().map(|entry| &entry.issue))
            .chain(self.atomics.values().map(|entry| &entry.issue))
    }

    pub(crate) fn iq_occupancy(&self) -> usize {
        self.issue_states()
            .filter(|issue| issue.status != IssueStatus::Complete)
            .count()
    }

    pub(crate) fn has_pending_issue(&self) -> bool {
        self.issue_states()
            .any(|issue| issue.status == IssueStatus::Pending)
    }

    pub(super) fn schedule(&mut self, seq: u64) {
        let issue = self
            .issue_entry_mut(seq)
            .expect("scheduled memory instruction");
        debug_assert!(issue.status == IssueStatus::Pending);
        issue.status = IssueStatus::Scheduled;
    }

    pub(super) fn begin_execution(&mut self, seq: u64) {
        let issue = self
            .issue_entry_mut(seq)
            .expect("scheduled memory instruction");
        debug_assert!(issue.status == IssueStatus::Scheduled);
        issue.status = IssueStatus::Pending;
    }

    pub(crate) fn mark_issued(&mut self, seq: u64) {
        let issue = self
            .issue_entry_mut(seq)
            .expect("issued memory instruction");
        debug_assert!(issue.status == IssueStatus::Pending);
        issue.status = IssueStatus::InFlight;
    }

    pub(crate) fn complete_issue(&mut self, seq: u64) {
        if let Some(issue) = self.issue_entry_mut(seq) {
            issue.status = IssueStatus::Complete;
        }
    }

    pub(crate) fn take_sources(&mut self, seq: u64) -> [Option<usize>; 2] {
        self.issue_entry_mut(seq)
            .map(|issue| std::mem::take(&mut issue.sources))
            .unwrap_or([None; 2])
    }

    pub(crate) fn set_translation(
        &mut self,
        seq: u64,
        translation: Option<Result<PhysicalAddress, Fault>>,
    ) {
        if let Some(issue) = self.issue_entry_mut(seq) {
            issue.walking = false;
            issue.translation = translation;
        }
    }

    pub(crate) fn set_walking(&mut self, seq: u64, walking: bool) {
        if let Some(issue) = self.issue_entry_mut(seq) {
            issue.walking = walking;
        }
    }

    pub(crate) fn is_walking(&self, seq: u64) -> bool {
        self.issue_entry(seq).is_some_and(|issue| issue.walking)
    }

    pub(crate) fn start_walk(&mut self, id: u64, seq: u64, walk: Walk) {
        if let Some(issue) = self.issue_entry_mut(seq) {
            issue.walking = true;
            issue.translation = None;
        }
        self.walks.insert(id, DataWalk { seq, walk });
    }

    pub(crate) fn continue_walk(&mut self, id: u64, seq: u64, walk: Walk) -> bool {
        let Some(issue) = self.issue_entry_mut(seq) else {
            return false;
        };
        issue.walking = true;
        issue.translation = None;
        self.walks.insert(id, DataWalk { seq, walk });
        true
    }

    pub(crate) fn take_walk(&mut self, id: u64) -> Option<DataWalk> {
        self.walks.remove(&id)
    }

    pub(crate) fn pending_store(&self, seq: u64) -> bool {
        self.stores
            .get(&seq)
            .is_some_and(|entry| entry.data.is_none() && !entry.ordered)
    }

    pub(crate) fn dependency_blocked(&self, seq: u64) -> bool {
        let dependency = self
            .loads
            .get(&seq)
            .and_then(|entry| entry.dependency)
            .or_else(|| self.stores.get(&seq).and_then(|entry| entry.dependency));
        dependency.is_some_and(|dependency| self.pending_store(dependency))
    }

    pub(crate) fn older_unresolved_load(&self, seq: u64) -> bool {
        self.loads
            .range(..seq)
            .any(|(_, entry)| matches!(entry.state, LoadState::Unknown))
    }

    pub(crate) fn wait_for_partial_store(
        &mut self,
        seq: u64,
        address: PhysicalAddress,
        size: usize,
    ) {
        self.loads.get_mut(&seq).expect("load slot").state = LoadState::Partial(address, size);
    }

    pub(crate) fn older_partial_load(
        &self,
        seq: u64,
        address: PhysicalAddress,
        size: usize,
    ) -> bool {
        self.loads.range(..seq).any(|(_, entry)| {
            matches!(entry.state, LoadState::Partial(start, len) if overlaps(address.0,size,start.0,len))
        })
    }

    pub(crate) fn older_ordered_store(&self, seq: u64) -> bool {
        self.stores.range(..seq).any(|(_, entry)| entry.ordered)
    }

    pub(crate) fn older_unresolved_store(&self, seq: u64) -> bool {
        self.stores
            .range(..seq)
            .any(|(_, entry)| entry.data.is_none())
    }

    pub(crate) fn resolve_load(&mut self, seq: u64) {
        if let Some(entry) = self.loads.get_mut(&seq)
            && matches!(entry.state, LoadState::Unknown)
        {
            entry.state = LoadState::Resolved;
        }
    }

    pub(crate) fn set_load_access(&mut self, seq: u64, physical: PhysicalAddress, size: usize) {
        if let Some(entry) = self.loads.get_mut(&seq) {
            entry.state = LoadState::Accessed(physical, size);
        }
    }

    pub(crate) fn set_store_data(&mut self, seq: u64, physical: PhysicalAddress, data: Vec<u8>) {
        if let Some(entry) = self.stores.get_mut(&seq) {
            entry.data = Some(StoreData { physical, data });
        }
    }

    pub(crate) fn mark_store_ordered(&mut self, seq: u64) {
        if let Some(entry) = self.stores.get_mut(&seq) {
            entry.ordered = true;
        }
    }

    #[cfg(test)]
    pub(crate) fn store_has_data(&self, seq: u64) -> bool {
        self.stores
            .get(&seq)
            .is_some_and(|entry| entry.data.is_some())
    }

    #[cfg(test)]
    pub(crate) fn load_access(&self, seq: u64) -> Option<(PhysicalAddress, usize)> {
        match self.loads.get(&seq)?.state {
            LoadState::Accessed(address, size) => Some((address, size)),
            _ => None,
        }
    }

    pub(crate) fn older_store_load(
        &self,
        seq: u64,
        address: u64,
        size: usize,
        committed: &Stores,
    ) -> stores::Load {
        let pending = self.stores.range(..seq).rev().filter_map(|(_, entry)| {
            let store = entry.data.as_ref()?;
            Some((store.physical.0, store.data.as_slice()))
        });
        committed.load(address, size, pending)
    }

    pub(crate) fn violation(
        &self,
        store_seq: u64,
        address: u64,
        size: usize,
    ) -> Option<(u64, u64)> {
        self.loads
            .range((Bound::Excluded(store_seq), Bound::Unbounded))
            .find_map(|(&seq, entry)| {
                matches!(entry.state, LoadState::Accessed(start,len) if overlaps(address,size,start.0,len)).then_some((seq,entry.issue.pc))
            })
    }

    pub(crate) fn commit(&mut self, seq: u64) -> Option<StoreData> {
        if let Some(mut store) = self.stores.remove(&seq) {
            return store.data.take();
        }
        self.loads.remove(&seq);
        self.atomics.remove(&seq);
        None
    }

    pub(crate) fn squash(&mut self, seq: u64, include: bool) -> Vec<SquashedMemory> {
        let mut removed = Vec::new();
        let remove = |entry_seq: u64| {
            if include {
                entry_seq >= seq
            } else {
                entry_seq > seq
            }
        };
        self.loads.retain(|&entry_seq, entry| {
            if remove(entry_seq) {
                removed.push(SquashedMemory {
                    sources: std::mem::take(&mut entry.issue.sources),
                    unissued: entry.issue.status == IssueStatus::Pending,
                });
                false
            } else {
                true
            }
        });
        self.stores.retain(|&entry_seq, entry| {
            if remove(entry_seq) {
                removed.push(SquashedMemory {
                    sources: std::mem::take(&mut entry.issue.sources),
                    unissued: entry.issue.status == IssueStatus::Pending,
                });
                false
            } else {
                true
            }
        });
        self.atomics.retain(|&entry_seq, entry| {
            if remove(entry_seq) {
                removed.push(SquashedMemory {
                    sources: std::mem::take(&mut entry.issue.sources),
                    unissued: entry.issue.status == IssueStatus::Pending,
                });
                false
            } else {
                true
            }
        });
        removed
    }

    pub(crate) fn clear(&mut self) {
        self.loads.clear();
        self.stores.clear();
        self.atomics.clear();
    }
}

fn overlaps(a: u64, size_a: usize, b: u64, size_b: usize) -> bool {
    u128::from(a) < u128::from(b) + size_b as u128 && u128::from(b) < u128::from(a) + size_a as u128
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forwards_complete_store_and_waits_on_partial_overlap() {
        let mut lsq = Lsq::new(2, 2);
        lsq.allocate_store(1, 0, 0, [None; 2], None);
        lsq.set_store_data(1, PhysicalAddress(8), vec![1, 2, 3, 4, 5, 6, 7, 8]);
        let committed = Stores::default();
        assert_eq!(
            lsq.older_store_load(2, 8, 4, &committed),
            stores::Load::Forward {
                data: vec![1, 2, 3, 4],
                pending: true,
            }
        );
        assert_eq!(
            lsq.older_store_load(2, 10, 8, &committed),
            stores::Load::Wait
        );
        assert_eq!(
            lsq.older_store_load(2, 32, 4, &committed),
            stores::Load::Read
        );
    }

    #[test]
    fn youngest_overlap_wins_across_both_store_queues() {
        let mut committed = Stores::default();
        committed.push(0, 8, vec![1, 2, 3, 4]);
        for (address, bytes, expected) in [
            (
                8,
                vec![5, 6, 7, 8],
                stores::Load::Forward {
                    data: vec![5, 6, 7, 8],
                    pending: true,
                },
            ),
            (9, vec![5], stores::Load::Wait),
            (
                12,
                vec![5],
                stores::Load::Forward {
                    data: vec![1, 2, 3, 4],
                    pending: false,
                },
            ),
        ] {
            let mut lsq = Lsq::new(1, 2);
            lsq.allocate_store(1, 0, 0, [None; 2], None);
            lsq.set_store_data(1, PhysicalAddress(address), bytes);
            lsq.allocate_store(3, 0, 0, [None; 2], None);
            lsq.set_store_data(3, PhysicalAddress(8), vec![9; 4]);
            assert_eq!(lsq.older_store_load(2, 8, 4, &committed), expected);
        }
    }

    #[test]
    fn violation_targets_oldest_younger_overlap_and_squash_frees_slots() {
        let mut lsq = Lsq::new(2, 2);
        lsq.allocate_store(1, 0, 0, [None; 2], None);
        lsq.allocate_load(2, 0x20, 0, [None; 2], None);
        lsq.set_load_access(2, PhysicalAddress(16), 4);
        lsq.allocate_load(3, 0x24, 0, [None; 2], None);
        lsq.set_load_access(3, PhysicalAddress(20), 4);
        assert_eq!(lsq.violation(1, 16, 4), Some((2, 0x20)));
        let squashed = lsq.squash(2, true);
        assert_eq!(squashed.len(), 2);
        assert_eq!(lsq.len_loads(), 0);
        assert_eq!(lsq.len_stores(), 1);
    }

    #[test]
    fn commit_returns_buffered_store_and_releases_slot() {
        let mut lsq = Lsq::new(2, 2);
        lsq.allocate_store(1, 0, 0, [None; 2], None);
        lsq.set_store_data(1, PhysicalAddress(8), vec![1, 2, 3, 4]);
        lsq.allocate_atomic(2, 8, 0, [None; 2]);
        let store = lsq.commit(1).unwrap();
        assert_eq!(store.physical, PhysicalAddress(8));
        assert_eq!(store.data, [1, 2, 3, 4]);
        assert!(!lsq.is_empty());
        lsq.commit(2);
        assert!(lsq.is_empty());
    }

    #[test]
    fn issue_readiness_tracks_operands_walks_and_sources() {
        let mut lsq = Lsq::new(2, 2);
        lsq.allocate_load(1, 0, 0, [Some(2), None], None);
        lsq.allocate_store(2, 4, 0, [None; 2], None);
        lsq.allocate_atomic(3, 8, 0, [None; 2]);
        let mut ready = [false; 4];
        assert_eq!(lsq.next_ready_after(None, &ready), Some(2));
        ready[2] = true;
        assert_eq!(lsq.next_ready_after(None, &ready), Some(1));
        lsq.set_walking(1, true);
        assert_eq!(lsq.next_ready_after(None, &ready), Some(2));
        lsq.set_translation(1, Some(Ok(PhysicalAddress(16))));
        assert_eq!(lsq.next_ready_after(None, &ready), Some(1));
        assert_eq!(lsq.take_sources(1), [Some(2), None]);
        assert_eq!(lsq.take_sources(1), [None; 2]);
        lsq.mark_issued(1);
        assert_eq!(lsq.next_ready_after(None, &ready), Some(2));
        assert_eq!(lsq.issue(1).unwrap().kind, MemoryKind::Load);
    }

    #[test]
    fn memory_iq_ownership_ends_at_completion_or_squash() {
        let mut lsq = Lsq::new(1, 1);
        lsq.allocate_load(1, 0, 0, [None; 2], None);
        lsq.allocate_store(2, 4, 0, [None; 2], None);
        lsq.allocate_atomic(3, 8, 0, [None; 2]);
        lsq.set_walking(1, true);
        assert_eq!(lsq.iq_occupancy(), 3);
        lsq.mark_issued(2);
        lsq.mark_issued(3);
        assert_eq!(lsq.iq_occupancy(), 3);
        lsq.complete_issue(3);
        assert_eq!(lsq.iq_occupancy(), 2);
        lsq.squash(2, true);
        assert_eq!(lsq.iq_occupancy(), 1);
        lsq.clear();
        assert_eq!(lsq.iq_occupancy(), 0);
    }

    #[test]
    fn squash_reports_sources_for_unissued_entries_only() {
        let mut lsq = Lsq::new(2, 2);
        lsq.allocate_load(1, 0, 0, [Some(4), None], None);
        lsq.allocate_store(2, 4, 0, [Some(5), None], None);
        lsq.mark_issued(2);
        lsq.take_sources(2);
        lsq.allocate_atomic(3, 8, 0, [Some(6), None]);
        let removed = lsq.squash(1, true);
        let unissued: Vec<_> = removed
            .iter()
            .filter(|entry| entry.unissued)
            .map(|entry| entry.sources)
            .collect();
        assert_eq!(unissued, vec![[Some(4), None], [Some(6), None]]);
        assert!(lsq.is_empty());
    }
}
