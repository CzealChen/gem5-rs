use std::collections::{BTreeMap, BTreeSet};

use crate::cpu::predictor::Prediction;
use crate::riscv::Class;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum IqClass {
    Barrier,
    System,
    Alu,
    Multiply,
    Divide,
}

impl IqClass {
    const ALL: [Self; 5] = [
        Self::Barrier,
        Self::System,
        Self::Alu,
        Self::Multiply,
        Self::Divide,
    ];

    pub(crate) fn classify(class: Class, atomic: bool) -> Option<Self> {
        if atomic {
            return None;
        }
        match class {
            Class::Load | Class::Store => None,
            Class::Barrier => Some(Self::Barrier),
            Class::System => Some(Self::System),
            Class::Multiply => Some(Self::Multiply),
            Class::Divide => Some(Self::Divide),
            _ => Some(Self::Alu),
        }
    }

    fn index(self) -> usize {
        self as usize
    }
}

#[derive(Clone)]
pub(crate) struct IqEntry {
    pub seq: u64,
    pub pc: u64,
    pub word: u32,
    pub class: Class,
    pub sources: [Option<usize>; 2],
    pub prediction: Prediction,
}

impl IqEntry {
    fn enqueue(self, ready: &mut [BTreeMap<u64, Self>; IqClass::ALL.len()]) {
        let class = IqClass::classify(self.class, false).expect("non-memory issue class");
        ready[class.index()].insert(self.seq, self);
    }
}

#[derive(Default)]
pub(super) struct IssueCursor {
    skipped: [bool; IqClass::ALL.len()],
}

#[derive(Clone, Copy)]
pub(super) struct Candidate {
    pub seq: u64,
    pub class: IqClass,
}

impl IssueCursor {
    pub fn skip(&mut self, class: IqClass) {
        self.skipped[class.index()] = true;
    }
}

#[derive(Default)]
struct Dependencies {
    consumers: Vec<Vec<u64>>,
    missing: BTreeMap<u64, usize>,
}

impl Dependencies {
    fn register(&mut self, seq: u64, sources: [Option<usize>; 2], ready: &[bool]) -> bool {
        let mut missing = 0;
        for phys in sources.into_iter().flatten() {
            if !ready[phys] {
                if self.consumers.len() <= phys {
                    self.consumers.resize_with(ready.len(), Vec::new);
                }
                self.consumers[phys].push(seq);
                missing += 1;
            }
        }
        if missing != 0 {
            self.missing.insert(seq, missing);
        }
        missing == 0
    }

    fn wake(&mut self, phys: usize) -> impl Iterator<Item = u64> {
        self.consumers
            .get_mut(phys)
            .into_iter()
            .flat_map(|list| list.drain(..))
            .filter(|seq| {
                let missing = self.missing.get_mut(seq).expect("waiting consumer");
                *missing -= 1;
                if *missing == 0 {
                    self.missing.remove(seq);
                    true
                } else {
                    false
                }
            })
    }

    fn squash(&mut self, discarded: &std::ops::Range<u64>) {
        for consumers in &mut self.consumers {
            consumers.retain(|seq| !discarded.contains(seq));
        }
        self.missing.retain(|seq, _| !discarded.contains(seq));
    }
}

#[derive(Default)]
pub(crate) struct IssueQueue {
    dependencies: Dependencies,
    waiting: BTreeMap<u64, IqEntry>,
    memory: BTreeSet<u64>,
    waiting_for_port: BTreeSet<u64>,
    ready: [BTreeMap<u64, IqEntry>; IqClass::ALL.len()],
}

impl IssueQueue {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn push(&mut self, entry: IqEntry, ready: &[bool]) {
        if self.dependencies.register(entry.seq, entry.sources, ready) {
            entry.enqueue(&mut self.ready);
        } else {
            self.waiting.insert(entry.seq, entry);
        }
    }

    pub(super) fn push_memory(&mut self, seq: u64, sources: [Option<usize>; 2], ready: &[bool]) {
        if self.dependencies.register(seq, sources, ready) {
            self.resume_memory(seq);
        }
    }

    pub(super) fn next_memory(&self, after: Option<u64>) -> Option<u64> {
        use std::ops::Bound::{Excluded, Unbounded};
        self.memory
            .range((after.map_or(Unbounded, Excluded), Unbounded))
            .next()
            .copied()
    }

    pub(super) fn suspend_memory(&mut self, seq: u64) {
        self.memory.remove(&seq);
    }

    pub(super) fn wait_for_port(&mut self, seq: u64) {
        self.suspend_memory(seq);
        self.waiting_for_port.insert(seq);
    }

    pub(super) fn port_available(&mut self) {
        self.memory.append(&mut self.waiting_for_port);
    }

    pub(super) fn resume_memory(&mut self, seq: u64) {
        if !self.waiting_for_port.contains(&seq) {
            self.memory.insert(seq);
        }
    }

    pub(super) fn wake(&mut self, phys: usize) {
        for seq in self.dependencies.wake(phys) {
            if let Some(entry) = self.waiting.remove(&seq) {
                entry.enqueue(&mut self.ready);
            } else {
                self.memory.insert(seq);
            }
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.waiting.len() + self.ready.iter().map(BTreeMap::len).sum::<usize>()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub(super) fn oldest_ready(&self, cursor: &IssueCursor) -> Option<Candidate> {
        IqClass::ALL
            .into_iter()
            .filter(|class| !cursor.skipped[class.index()])
            .filter_map(|class| {
                let (&seq, _) = self.ready[class.index()].first_key_value()?;
                Some(Candidate { seq, class })
            })
            .min_by_key(|candidate| candidate.seq)
    }

    pub(super) fn take(&mut self, candidate: Candidate) -> IqEntry {
        self.ready[candidate.class.index()]
            .remove(&candidate.seq)
            .expect("ready instruction")
    }

    pub(crate) fn squash(&mut self, discarded: &std::ops::Range<u64>) -> Vec<IqEntry> {
        let mut removed = Vec::new();
        self.dependencies.squash(discarded);
        self.memory.retain(|seq| !discarded.contains(seq));
        self.waiting_for_port.retain(|seq| !discarded.contains(seq));
        removed.extend(
            self.waiting
                .extract_if(discarded.clone(), |_, _| true)
                .map(|(_, entry)| entry),
        );
        for queue in &mut self.ready {
            removed.extend(
                queue
                    .extract_if(discarded.clone(), |_, _| true)
                    .map(|(_, entry)| entry),
            );
        }
        removed
    }

    pub(crate) fn clear(&mut self) {
        *self = Self::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(seq: u64, class: Class, sources: [Option<usize>; 2]) -> IqEntry {
        IqEntry {
            seq,
            pc: seq * 4,
            word: 0,
            class,
            sources,
            prediction: Prediction {
                next: 0,
                taken: false,
                hit: false,
                ras: false,
                context: Default::default(),
            },
        }
    }

    #[test]
    fn memory_wakes_in_age_order_and_waits_for_retry_after_issue() {
        let mut iq = IssueQueue::new();
        iq.push_memory(1, [Some(1), None], &[false; 2]);
        iq.push_memory(2, [None; 2], &[]);
        iq.push_memory(3, [Some(1), None], &[false; 2]);
        iq.push_memory(4, [None; 2], &[]);
        iq.squash(&(3..5));
        assert_eq!(iq.next_memory(None), Some(2));
        iq.wake(1);
        assert_eq!(iq.next_memory(None), Some(1));
        assert_eq!(iq.next_memory(Some(1)), Some(2));
        assert_eq!(iq.next_memory(Some(2)), None);
        iq.suspend_memory(1);
        assert_eq!(iq.next_memory(None), Some(2));
        iq.resume_memory(1);
        assert_eq!(iq.next_memory(None), Some(1));
        assert_eq!(iq.len(), 0);
        iq.clear();
        assert_eq!(iq.next_memory(None), None);
    }

    #[test]
    fn wakeup_satisfies_duplicate_operands_and_preserves_other_waiters() {
        let mut iq = IssueQueue::new();
        let ready = [false; 4];
        iq.push(entry(1, Class::Alu, [Some(2), Some(3)]), &ready);
        iq.push(entry(2, Class::Alu, [Some(2), Some(2)]), &ready);
        iq.push(entry(3, Class::Multiply, [Some(3), None]), &ready);
        iq.squash(&(3..4));
        let cursor = IssueCursor::default();
        assert!(iq.oldest_ready(&cursor).is_none());
        iq.wake(2);
        let candidate = iq.oldest_ready(&cursor).unwrap();
        assert_eq!(iq.take(candidate).seq, 2);
        assert!(iq.oldest_ready(&cursor).is_none());
        iq.wake(3);
        let candidate = iq.oldest_ready(&cursor).unwrap();
        assert_eq!(iq.take(candidate).seq, 1);
        assert!(iq.oldest_ready(&cursor).is_none());
    }

    #[test]
    fn buckets_are_organized_by_issue_class() {
        let mut iq = IssueQueue::new();
        iq.push(entry(1, Class::Alu, [None; 2]), &[]);
        iq.push(entry(2, Class::Multiply, [None; 2]), &[]);
        iq.push(entry(3, Class::Divide, [None; 2]), &[]);
        iq.push(entry(4, Class::Branch, [None; 2]), &[]);
        assert_eq!(iq.len(), 4);
        let mut cursor = IssueCursor::default();
        for (seq, class) in [
            (1, IqClass::Alu),
            (2, IqClass::Multiply),
            (3, IqClass::Divide),
        ] {
            assert_eq!(iq.oldest_ready(&cursor).unwrap().seq, seq);
            cursor.skip(class);
        }
        assert!(iq.oldest_ready(&cursor).is_none());
    }

    #[test]
    fn oldest_ready_merges_classes_in_program_order() {
        let mut iq = IssueQueue::new();
        let mut ready = [false; 10];
        ready[8] = true;
        iq.push(entry(1, Class::Multiply, [Some(9), None]), &ready);
        iq.push(entry(2, Class::Alu, [Some(8), None]), &ready);
        iq.push(entry(3, Class::Divide, [Some(8), None]), &ready);
        let mut cursor = IssueCursor::default();
        assert_eq!(iq.oldest_ready(&cursor).unwrap().seq, 2);
        cursor.skip(IqClass::Alu);
        assert_eq!(iq.oldest_ready(&cursor).unwrap().seq, 3);
        iq.wake(9);
        assert_eq!(iq.oldest_ready(&IssueCursor::default()).unwrap().seq, 1);
    }

    #[test]
    fn take_and_squash_remove_entries_without_reordering() {
        let mut iq = IssueQueue::new();
        iq.push(entry(1, Class::Alu, [None; 2]), &[]);
        iq.push(entry(2, Class::Multiply, [None; 2]), &[]);
        iq.push(entry(3, Class::Alu, [None; 2]), &[]);
        let mut cursor = IssueCursor::default();
        cursor.skip(IqClass::Alu);
        let candidate = iq.oldest_ready(&cursor).unwrap();
        assert_eq!(iq.take(candidate).seq, 2);
        let removed = iq.squash(&(2..u64::MAX));
        assert_eq!(
            removed.iter().map(|entry| entry.seq).collect::<Vec<_>>(),
            [3]
        );
        assert_eq!(iq.len(), 1);
        assert_eq!(iq.oldest_ready(&IssueCursor::default()).unwrap().seq, 1);
        iq.clear();
        assert!(iq.is_empty());
    }
}
