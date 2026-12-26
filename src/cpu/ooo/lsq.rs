use std::collections::BTreeMap;
use std::ops::Bound;

use crate::address::{PhysicalAddress, VirtualAddress};
use crate::cpu::stores::{self, Stores};
use crate::riscv::{Fault, Pending};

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
    LoadReserved,
}

impl MemoryKind {
    pub(super) fn queue(self) -> Self {
        match self {
            Self::Load | Self::LoadReserved => Self::Load,
            Self::Store | Self::Atomic => Self::Store,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum IssueStatus {
    Pending,
    Scheduled,
    Issued,
    Responded,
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
    Reserved,
    Ordered,
    Unknown,
    Partial(PhysicalAddress, usize),
    Accessed(VirtualAddress, usize, LoadOrder),
}

#[derive(Clone, Copy)]
enum LoadOrder {
    Normal,
    Invalidated,
    Reordered,
}

struct LoadEntry {
    issue: IssueState,
    state: LoadState,
}

#[derive(Default)]
struct IssueCounts {
    occupied: usize,
    pending: usize,
}

impl IssueCounts {
    fn allocate(&mut self, pc: u64, word: u32, sources: [Option<usize>; 2]) -> IssueState {
        self.occupied += 1;
        self.pending += 1;
        IssueState {
            pc,
            word,
            sources,
            walking: false,
            translation: None,
            status: IssueStatus::Pending,
        }
    }

    fn release(&mut self, status: IssueStatus) {
        self.occupied -= usize::from(status != IssueStatus::Complete);
        self.pending -= usize::from(status == IssueStatus::Pending);
    }
}

impl IssueState {
    fn physical(&self) -> Option<PhysicalAddress> {
        self.translation.as_ref()?.as_ref().ok().copied()
    }
}

impl LoadEntry {
    fn overlaps_physical(&self, address: PhysicalAddress, size: usize) -> bool {
        matches!(self.state, LoadState::Accessed(_, len, _) if self.issue.physical().is_some_and(|start|overlaps(address.0,size,start.0,len,0)))
    }

    fn conflicts(
        &self,
        address: VirtualAddress,
        physical: Option<PhysicalAddress>,
        size: usize,
        shift: u8,
    ) -> bool {
        let LoadState::Accessed(start, len, _) = self.state else {
            return false;
        };
        overlaps(address.0, size, start.0, len, shift)
            || physical.is_some_and(|a| self.overlaps_physical(a, size))
    }
}

struct StoreEntry {
    issue: IssueState,
    ordered: bool,
    waiting_write: Option<Box<(Pending, PhysicalAddress)>>,
    data: Option<StoreData>,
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
    atomics: BTreeMap<u64, IssueState>,
    counts: IssueCounts,
}

impl Lsq {
    pub(crate) fn new(load_limit: usize, store_limit: usize) -> Self {
        Self {
            load_limit,
            store_limit,
            loads: BTreeMap::new(),
            stores: BTreeMap::new(),
            atomics: BTreeMap::new(),
            counts: IssueCounts::default(),
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.loads.is_empty() && self.stores.is_empty() && self.atomics.is_empty()
    }

    pub(crate) fn len_loads(&self) -> usize {
        self.loads.len()
    }

    pub(crate) fn len_stores(&self) -> usize {
        self.stores.len()
            + self
                .atomics
                .values()
                .filter(|issue| {
                    !matches!(issue.status, IssueStatus::Responded | IssueStatus::Complete)
                })
                .count()
    }

    pub(crate) fn can_allocate_load(&self) -> bool {
        self.loads.len() < self.load_limit
    }

    pub(crate) fn can_allocate_store(&self) -> bool {
        self.len_stores() < self.store_limit
    }

    pub(crate) fn allocate_load(
        &mut self,
        seq: u64,
        pc: u64,
        word: u32,
        sources: [Option<usize>; 2],
    ) {
        debug_assert!(self.can_allocate_load());
        self.loads.insert(
            seq,
            LoadEntry {
                issue: self.counts.allocate(pc, word, sources),
                state: LoadState::Unknown,
            },
        );
    }

    pub(super) fn allocate_reserved(
        &mut self,
        seq: u64,
        pc: u64,
        word: u32,
        sources: [Option<usize>; 2],
    ) {
        self.allocate_load(seq, pc, word, sources);
        self.loads.get_mut(&seq).unwrap().state = LoadState::Reserved;
    }

    pub(crate) fn allocate_store(
        &mut self,
        seq: u64,
        pc: u64,
        word: u32,
        sources: [Option<usize>; 2],
    ) {
        debug_assert!(self.can_allocate_store());
        self.stores.insert(
            seq,
            StoreEntry {
                issue: self.counts.allocate(pc, word, sources),
                ordered: false,
                waiting_write: None,
                data: None,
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
        debug_assert!(self.can_allocate_store());
        self.atomics
            .insert(seq, self.counts.allocate(pc, word, sources));
    }

    pub(super) fn release_atomic_store(&mut self, seq: u64) -> bool {
        if let Some(issue) = self.atomics.get_mut(&seq) {
            debug_assert!(issue.status == IssueStatus::Issued);
            issue.status = IssueStatus::Responded;
            return true;
        }
        false
    }

    pub(super) fn stage_write(&mut self, seq: u64, pending: Pending, physical: PhysicalAddress) {
        let store = self.stores.get_mut(&seq).expect("ordered store");
        store.waiting_write = Some(Box::new((pending, physical)));
        self.complete_issue(seq);
    }

    pub(super) fn take_write(&mut self, seq: u64) -> Option<(Pending, PhysicalAddress)> {
        self.stores
            .get_mut(&seq)?
            .waiting_write
            .take()
            .map(|write| *write)
    }

    fn issue_entry(&self, seq: u64) -> Option<&IssueState> {
        if let Some(entry) = self.loads.get(&seq) {
            return Some(&entry.issue);
        }
        if let Some(entry) = self.stores.get(&seq) {
            return Some(&entry.issue);
        }
        self.atomics.get(&seq)
    }

    fn issue_entry_mut(&mut self, seq: u64) -> Option<&mut IssueState> {
        if let Some(entry) = self.loads.get_mut(&seq) {
            return Some(&mut entry.issue);
        }
        if let Some(entry) = self.stores.get_mut(&seq) {
            return Some(&mut entry.issue);
        }
        self.atomics.get_mut(&seq)
    }

    pub(super) fn can_retry(&self, seq: u64) -> bool {
        self.issue_entry(seq)
            .is_some_and(|issue| issue.status == IssueStatus::Pending && !issue.walking)
    }

    pub(crate) fn issue(&self, seq: u64) -> Option<MemoryIssue> {
        let (kind, issue) = if let Some(entry) = self.loads.get(&seq) {
            (
                if matches!(entry.state, LoadState::Reserved) {
                    MemoryKind::LoadReserved
                } else {
                    MemoryKind::Load
                },
                &entry.issue,
            )
        } else if let Some(entry) = self.stores.get(&seq) {
            (MemoryKind::Store, &entry.issue)
        } else {
            (MemoryKind::Atomic, self.atomics.get(&seq)?)
        };
        Some(MemoryIssue {
            pc: issue.pc,
            word: issue.word,
            kind,
            sources: issue.sources,
            translation: issue.translation,
        })
    }

    pub(crate) fn iq_occupancy(&self) -> usize {
        self.counts.occupied
    }

    pub(crate) fn has_pending_issue(&self) -> bool {
        self.counts.pending != 0
    }

    pub(super) fn schedule(&mut self, seq: u64) {
        let issue = self
            .issue_entry_mut(seq)
            .expect("scheduled memory instruction");
        debug_assert!(issue.status == IssueStatus::Pending);
        issue.status = IssueStatus::Scheduled;
        self.counts.pending -= 1;
    }

    pub(super) fn begin_execution(&mut self, seq: u64) {
        let issue = self
            .issue_entry_mut(seq)
            .expect("scheduled memory instruction");
        debug_assert!(issue.status == IssueStatus::Scheduled);
        issue.status = IssueStatus::Pending;
        self.counts.pending += 1;
    }

    pub(crate) fn mark_issued(&mut self, seq: u64) {
        let issue = self
            .issue_entry_mut(seq)
            .expect("issued memory instruction");
        debug_assert!(issue.status == IssueStatus::Pending);
        issue.status = IssueStatus::Issued;
        self.counts.pending -= 1;
    }

    pub(crate) fn complete_issue(&mut self, seq: u64) {
        if let Some(issue) = self.issue_entry_mut(seq) {
            let prior = std::mem::replace(&mut issue.status, IssueStatus::Complete);
            self.counts.release(prior);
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

    pub(super) fn mark_load_ordered(&mut self, seq: u64) {
        self.loads.get_mut(&seq).expect("load slot").state = LoadState::Ordered;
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
            matches!(entry.state, LoadState::Partial(start, len) if overlaps(address.0, size, start.0, len, 0))
        })
    }

    pub(crate) fn older_ordered_access(&self, seq: u64) -> bool {
        self.stores.range(..seq).any(|(_, entry)| entry.ordered)
            || self
                .loads
                .range(..seq)
                .any(|(_, entry)| matches!(entry.state, LoadState::Ordered))
    }

    pub(crate) fn set_load_access(&mut self, seq: u64, effective: VirtualAddress, size: usize) {
        if let Some(entry) = self.loads.get_mut(&seq)
            && !matches!(entry.state, LoadState::Ordered)
        {
            entry.state = LoadState::Accessed(effective, size, LoadOrder::Normal);
        }
    }

    pub(super) fn check_load_order(&mut self, seq: u64, shift: u8) -> Option<u64> {
        let older = self.loads.get(&seq)?;
        let LoadState::Accessed(address, size, _) = older.state else {
            return None;
        };
        let physical = older.issue.physical();
        for (&younger, entry) in self
            .loads
            .range_mut((Bound::Excluded(seq), Bound::Unbounded))
        {
            if entry.conflicts(address, physical, size, shift)
                && let LoadState::Accessed(_, _, ref mut order) = entry.state
            {
                if matches!(order, LoadOrder::Invalidated) {
                    return Some(younger);
                }
                *order = LoadOrder::Reordered;
            }
        }
        None
    }

    pub(super) fn younger_pte_reader(&self, seq: u64, address: PhysicalAddress) -> Option<u64> {
        self.loads
            .range((Bound::Excluded(seq), Bound::Unbounded))
            .find_map(|(&id, entry)| {
                entry
                    .overlaps_physical(address, size_of::<u64>())
                    .then_some(id)
            })
    }

    pub(super) fn snoop(
        &mut self,
        address: PhysicalAddress,
        size: usize,
        access: Option<&crate::memory::access::PortAccess>,
    ) -> Option<u64> {
        for (&seq, entry) in self.loads.iter_mut().skip(1) {
            let LoadState::Accessed(_, len, ref mut order) = entry.state else {
                continue;
            };
            if let Some(start) = entry.issue.physical()
                && overlaps(
                    address.0,
                    size,
                    start.0,
                    len,
                    access.map_or(0, |port| port.snoop_shift(start)),
                )
            {
                if matches!(order, LoadOrder::Reordered) {
                    return Some(seq);
                }
                *order = LoadOrder::Invalidated;
            }
        }
        None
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
    pub(crate) fn load_access(&self, seq: u64) -> Option<(VirtualAddress, usize)> {
        match self.loads.get(&seq)?.state {
            LoadState::Accessed(address, size, _) => Some((address, size)),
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
        address: VirtualAddress,
        size: usize,
        shift: u8,
    ) -> Option<(u64, u64)> {
        let physical = self.issue_entry(store_seq).and_then(IssueState::physical);
        self.loads
            .range((Bound::Excluded(store_seq), Bound::Unbounded))
            .find_map(|(&seq, entry)| {
                entry
                    .conflicts(address, physical, size, shift)
                    .then_some((seq, entry.issue.pc))
            })
    }

    pub(crate) fn commit(&mut self, seq: u64) -> Option<StoreData> {
        if let Some(mut store) = self.stores.remove(&seq) {
            self.counts.release(store.issue.status);
            return store.data.take();
        }
        if let Some(load) = self.loads.remove(&seq) {
            self.counts.release(load.issue.status);
        } else if let Some(atomic) = self.atomics.remove(&seq) {
            self.counts.release(atomic.status);
        }
        None
    }

    pub(crate) fn squash(&mut self, discarded: &std::ops::Range<u64>) -> Vec<SquashedMemory> {
        let mut removed = Vec::new();
        let mut retain = |seq: u64, issue: &mut IssueState| {
            if !discarded.contains(&seq) {
                return true;
            }
            self.counts.release(issue.status);
            removed.push(SquashedMemory {
                sources: std::mem::take(&mut issue.sources),
                unissued: issue.status == IssueStatus::Pending,
            });
            false
        };
        self.loads
            .retain(|&seq, entry| retain(seq, &mut entry.issue));
        self.stores
            .retain(|&seq, entry| retain(seq, &mut entry.issue));
        self.atomics.retain(|&seq, issue| retain(seq, issue));
        removed
    }

    pub(crate) fn clear(&mut self) {
        self.loads.clear();
        self.stores.clear();
        self.atomics.clear();
        self.counts = IssueCounts::default();
    }
}

fn overlaps(a: u64, size_a: usize, b: u64, size_b: usize, shift: u8) -> bool {
    let last = |start: u64, size: usize| start.saturating_add(size as u64 - 1) >> shift;
    a >> shift <= last(b, size_b) && b >> shift <= last(a, size_a)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forwards_complete_store_and_waits_on_partial_overlap() {
        let mut lsq = Lsq::new(2, 2);
        lsq.allocate_store(1, 0, 0, [None; 2]);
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
            lsq.allocate_store(1, 0, 0, [None; 2]);
            lsq.set_store_data(1, PhysicalAddress(address), bytes);
            lsq.allocate_store(3, 0, 0, [None; 2]);
            lsq.set_store_data(3, PhysicalAddress(8), vec![9; 4]);
            assert_eq!(lsq.older_store_load(2, 8, 4, &committed), expected);
        }
    }

    #[test]
    fn violation_targets_oldest_younger_overlap_and_squash_frees_slots() {
        let mut lsq = Lsq::new(2, 2);
        lsq.allocate_store(1, 0, 0, [None; 2]);
        lsq.allocate_load(2, 0x20, 0, [None; 2]);
        lsq.set_load_access(2, VirtualAddress(16), 4);
        lsq.allocate_load(3, 0x24, 0, [None; 2]);
        lsq.set_load_access(3, VirtualAddress(20), 4);
        assert_eq!(lsq.violation(1, VirtualAddress(20), 4, 0), Some((3, 0x24)));
        assert_eq!(lsq.violation(1, VirtualAddress(20), 4, 4), Some((2, 0x20)));
        let squashed = lsq.squash(&(2..u64::MAX));
        assert_eq!(squashed.len(), 2);
        assert_eq!(lsq.len_loads(), 0);
        assert_eq!(lsq.len_stores(), 1);
    }

    #[test]
    fn commit_returns_buffered_store_and_releases_slot() {
        let mut lsq = Lsq::new(2, 2);
        lsq.allocate_store(1, 0, 0, [None; 2]);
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
        lsq.allocate_load(1, 0, 0, [Some(2), None]);
        lsq.allocate_store(2, 4, 0, [None; 2]);
        lsq.allocate_atomic(3, 8, 0, [None; 2]);
        assert!(lsq.can_retry(1));
        lsq.set_walking(1, true);
        assert!(!lsq.can_retry(1));
        lsq.set_translation(1, Some(Ok(PhysicalAddress(16))));
        assert!(lsq.can_retry(1));
        assert_eq!(lsq.take_sources(1), [Some(2), None]);
        assert_eq!(lsq.take_sources(1), [None; 2]);
        lsq.mark_issued(1);
        assert!(!lsq.can_retry(1));
        assert_eq!(lsq.issue(1).unwrap().kind, MemoryKind::Load);
    }

    #[test]
    fn scheduled_memory_keeps_occupancy_and_becomes_pending_again_on_retry() {
        let mut lsq = Lsq::new(1, 1);
        lsq.allocate_load(1, 0, 0, [None; 2]);
        lsq.schedule(1);
        assert_eq!(lsq.iq_occupancy(), 1);
        assert!(!lsq.has_pending_issue());
        lsq.begin_execution(1);
        assert!(lsq.has_pending_issue());
        lsq.mark_issued(1);
        assert!(!lsq.has_pending_issue());
        lsq.complete_issue(1);
        lsq.complete_issue(1);
        assert_eq!(lsq.iq_occupancy(), 0);
        lsq.commit(1);
        lsq.allocate_atomic(2, 0, 0, [None; 2]);
        lsq.squash(&(2..3));
        assert!(!lsq.has_pending_issue());
        assert_eq!(lsq.iq_occupancy(), 0);
    }

    #[test]
    fn memory_iq_ownership_ends_at_completion_or_squash() {
        let mut lsq = Lsq::new(1, 2);
        lsq.allocate_load(1, 0, 0, [None; 2]);
        lsq.allocate_store(2, 4, 0, [None; 2]);
        lsq.allocate_atomic(3, 8, 0, [None; 2]);
        lsq.set_walking(1, true);
        assert_eq!(lsq.iq_occupancy(), 3);
        lsq.mark_issued(2);
        lsq.mark_issued(3);
        assert_eq!(lsq.iq_occupancy(), 3);
        lsq.complete_issue(3);
        assert_eq!(lsq.iq_occupancy(), 2);
        lsq.squash(&(2..u64::MAX));
        assert_eq!(lsq.iq_occupancy(), 1);
        lsq.clear();
        assert_eq!(lsq.iq_occupancy(), 0);
    }

    #[test]
    fn squash_reports_sources_for_unissued_entries_only() {
        let mut lsq = Lsq::new(2, 2);
        lsq.allocate_load(1, 0, 0, [Some(4), None]);
        lsq.allocate_store(2, 4, 0, [Some(5), None]);
        lsq.mark_issued(2);
        lsq.take_sources(2);
        lsq.allocate_atomic(3, 8, 0, [Some(6), None]);
        let removed = lsq.squash(&(1..u64::MAX));
        let unissued: Vec<_> = removed
            .iter()
            .filter(|entry| entry.unissued)
            .map(|entry| entry.sources)
            .collect();
        assert_eq!(unissued, vec![[Some(4), None], [Some(6), None]]);
        assert!(lsq.is_empty());
    }
}
