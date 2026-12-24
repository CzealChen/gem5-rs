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
    const ALL: [Self; 3] = [Self::Alu, Self::Multiply, Self::Divide];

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
    pub branch_history: Option<u64>,
}

#[derive(Default)]
pub(super) struct IssueCursor {
    positions: [usize; IqClass::ALL.len()],
}

#[derive(Clone, Copy)]
pub(super) struct Candidate {
    pub seq: u64,
    pub class: IqClass,
    position: usize,
}

impl IssueCursor {
    pub fn skip(&mut self, class: IqClass) {
        self.positions[class.index()] = usize::MAX;
    }
}

pub(crate) struct IssueQueue {
    buckets: [VecDeque<IqEntry>; IqClass::ALL.len()],
}

impl IssueQueue {
    pub(crate) fn new() -> Self {
        Self {
            buckets: Default::default(),
        }
    }

    pub(crate) fn push(&mut self, entry: IqEntry) {
        let class = IqClass::classify(entry.class, false).expect("non-memory issue class");
        self.buckets[class.index()].push_back(entry);
    }

    pub(crate) fn len(&self) -> usize {
        self.buckets.iter().map(VecDeque::len).sum()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub(super) fn oldest_ready(
        &self,
        cursor: &mut IssueCursor,
        phys_ready: &[bool],
    ) -> Option<Candidate> {
        IqClass::ALL
            .into_iter()
            .filter_map(|class| {
                let position = &mut cursor.positions[class.index()];
                let bucket = &self.buckets[class.index()];
                while let Some(entry) = bucket.get(*position) {
                    if entry
                        .sources
                        .iter()
                        .all(|source| source.is_none_or(|phys| phys_ready[phys]))
                    {
                        return Some(Candidate {
                            seq: entry.seq,
                            class,
                            position: *position,
                        });
                    }
                    *position += 1;
                }
                None
            })
            .min_by_key(|candidate| candidate.seq)
    }

    pub(super) fn take(&mut self, candidate: Candidate) -> IqEntry {
        let entry = self.buckets[candidate.class.index()]
            .remove(candidate.position)
            .expect("ready instruction");
        debug_assert_eq!(entry.seq, candidate.seq);
        entry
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
    fn oldest_ready_merges_classes_in_program_order() {
        let mut iq = IssueQueue::new();
        iq.push(entry(1, Class::Multiply, [Some(9), None]));
        iq.push(entry(2, Class::Alu, [Some(8), None]));
        iq.push(entry(3, Class::Divide, [Some(8), None]));
        let mut ready = [false; 10];
        ready[8] = true;
        let mut cursor = IssueCursor::default();
        assert_eq!(iq.oldest_ready(&mut cursor, &ready).unwrap().seq, 2);
        cursor.skip(IqClass::Alu);
        assert_eq!(iq.oldest_ready(&mut cursor, &ready).unwrap().seq, 3);
        ready[9] = true;
        assert_eq!(
            iq.oldest_ready(&mut IssueCursor::default(), &ready)
                .unwrap()
                .seq,
            1
        );
    }

    #[test]
    fn take_and_squash_remove_entries_without_reordering() {
        let mut iq = IssueQueue::new();
        iq.push(entry(1, Class::Alu, [None; 2]));
        iq.push(entry(2, Class::Multiply, [None; 2]));
        iq.push(entry(3, Class::Alu, [None; 2]));
        let mut cursor = IssueCursor::default();
        cursor.skip(IqClass::Alu);
        let candidate = iq.oldest_ready(&mut cursor, &[]).unwrap();
        assert_eq!(iq.take(candidate).seq, 2);
        let removed = iq.squash(2, true);
        assert_eq!(
            removed.iter().map(|entry| entry.seq).collect::<Vec<_>>(),
            [3]
        );
        assert_eq!(iq.len(), 1);
        assert_eq!(
            iq.oldest_ready(&mut IssueCursor::default(), &[])
                .unwrap()
                .seq,
            1
        );
        iq.clear();
        assert!(iq.is_empty());
    }
}
