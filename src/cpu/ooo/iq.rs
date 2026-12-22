use std::collections::VecDeque;

use crate::cpu::predictor::Prediction;
use crate::riscv::Class;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum IqClass {
    Alu,
    Multiply,
    Divide,
}

impl IqClass {
    pub(crate) fn classify(class: Class, atomic: bool) -> Option<Self> {
        if atomic {
            return None;
        }
        match class {
            Class::Load | Class::Store => None,
            Class::Multiply => Some(Self::Multiply),
            Class::Divide => Some(Self::Divide),
            _ => Some(Self::Alu),
        }
    }

    fn index(self) -> usize {
        match self {
            Self::Alu => 0,
            Self::Multiply => 1,
            Self::Divide => 2,
        }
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
    pub branch_history: Option<u64>,
}

pub(crate) struct IssueQueue {
    buckets: [VecDeque<IqEntry>; 3],
}

impl IssueQueue {
    pub(crate) fn new() -> Self {
        Self {
            buckets: [VecDeque::new(), VecDeque::new(), VecDeque::new()],
        }
    }

    fn class_of(class: Class) -> IqClass {
        IqClass::classify(class, false).expect("non-memory issue class")
    }

    pub(crate) fn push(&mut self, entry: IqEntry) {
        let bucket = Self::class_of(entry.class).index();
        self.buckets[bucket].push_back(entry);
    }

    pub(crate) fn len(&self) -> usize {
        self.buckets.iter().map(VecDeque::len).sum()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub(crate) fn next_ready_after(&self, after: Option<u64>, phys_ready: &[bool]) -> Option<u64> {
        let mut best: Option<u64> = None;
        for bucket in &self.buckets {
            for entry in bucket {
                if after.is_some_and(|after| entry.seq <= after) {
                    continue;
                }
                let ready = entry
                    .sources
                    .iter()
                    .all(|source| source.is_none_or(|phys| phys_ready[phys]));
                if ready && best.is_none_or(|best_seq| entry.seq < best_seq) {
                    best = Some(entry.seq);
                }
            }
        }
        best
    }

    pub(crate) fn get(&self, seq: u64) -> Option<&IqEntry> {
        self.buckets
            .iter()
            .flat_map(|bucket| bucket.iter())
            .find(|entry| entry.seq == seq)
    }

    pub(crate) fn take(&mut self, seq: u64) -> Option<IqEntry> {
        for bucket in &mut self.buckets {
            if let Some(index) = bucket.iter().position(|entry| entry.seq == seq) {
                return bucket.remove(index);
            }
        }
        None
    }

    pub(crate) fn squash(&mut self, seq: u64, include: bool) -> Vec<IqEntry> {
        let mut removed = Vec::new();
        for bucket in &mut self.buckets {
            let mut kept = VecDeque::with_capacity(bucket.len());
            while let Some(entry) = bucket.pop_front() {
                let remove = if include {
                    entry.seq >= seq
                } else {
                    entry.seq > seq
                };
                if remove {
                    removed.push(entry);
                } else {
                    kept.push_back(entry);
                }
            }
            *bucket = kept;
        }
        removed
    }

    pub(crate) fn clear(&mut self) {
        for bucket in &mut self.buckets {
            bucket.clear();
        }
    }

    #[cfg(test)]
    fn class_len(&self, class: IqClass) -> usize {
        self.buckets[class.index()].len()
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
            branch_history: None,
        }
    }

    #[test]
    fn buckets_are_organized_by_issue_class() {
        let mut iq = IssueQueue::new();
        iq.push(entry(1, Class::Alu, [None; 2]));
        iq.push(entry(2, Class::Multiply, [None; 2]));
        iq.push(entry(3, Class::Divide, [None; 2]));
        iq.push(entry(4, Class::Branch, [None; 2]));
        assert_eq!(iq.class_len(IqClass::Alu), 2);
        assert_eq!(iq.class_len(IqClass::Multiply), 1);
        assert_eq!(iq.class_len(IqClass::Divide), 1);
        assert_eq!(iq.len(), 4);
    }

    #[test]
    fn next_ready_after_merges_classes_in_program_order() {
        let mut iq = IssueQueue::new();
        iq.push(entry(1, Class::Multiply, [Some(9), None]));
        iq.push(entry(2, Class::Alu, [Some(8), None]));
        iq.push(entry(3, Class::Divide, [Some(8), None]));
        let mut ready = [false; 10];
        ready[8] = true;
        assert_eq!(iq.next_ready_after(None, &ready), Some(2));
        assert_eq!(iq.next_ready_after(Some(2), &ready), Some(3));
        ready[9] = true;
        assert_eq!(iq.next_ready_after(None, &ready), Some(1));
    }

    #[test]
    fn take_and_squash_remove_entries_without_reordering() {
        let mut iq = IssueQueue::new();
        iq.push(entry(1, Class::Alu, [None; 2]));
        iq.push(entry(2, Class::Multiply, [None; 2]));
        iq.push(entry(3, Class::Alu, [None; 2]));
        assert_eq!(iq.take(2).map(|entry| entry.seq), Some(2));
        let removed = iq.squash(2, true);
        assert_eq!(
            removed.iter().map(|entry| entry.seq).collect::<Vec<_>>(),
            [3]
        );
        assert_eq!(iq.len(), 1);
        assert!(iq.get(1).is_some());
        iq.clear();
        assert!(iq.is_empty());
    }
}
