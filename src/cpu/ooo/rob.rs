use super::stages::TimeBuffer;
use super::*;

#[derive(Clone, Copy, Eq, PartialEq)]
enum Completion {
    Pending,
    WrittenBack,
    Ready,
}

pub(super) struct DynInst {
    pub(super) arrives_at: u64,
    pub(super) pc: u64,
    pub(super) word: u32,
    pub(super) rd_phys: Option<usize>,
    pub(super) serializing: bool,
    pub(super) memory_barrier: bool,
    pub(super) gate: CommitGate,
    completion: Completion,
    pub(super) commit: Option<riscv::Commit>,
    pub(super) fault: Option<Fault>,
    pub(super) effect: Option<MemoryEffect>,
    pub(super) training: Option<TrainingData>,
    pub(super) fetch_history: HistoryMark,
    pub(super) sync_id: Option<u64>,
    pub(super) exit_code: Option<u64>,
    pub(super) service: Option<crate::m5::Operation>,
    pub(super) clock: Option<crate::machine::ClockSample>,
}

impl DynInst {
    pub(super) fn awaiting_writeback(&self) -> bool {
        self.completion == Completion::Pending
    }

    pub(super) fn ready(&self) -> bool {
        self.completion == Completion::Ready
    }

    pub(super) fn make_ready(&mut self) {
        assert!(!self.ready());
        self.completion = Completion::Ready;
    }

    pub(super) fn new(pc: u64, word: u32, arrives_at: u64, fetch_history: HistoryMark) -> Self {
        Self {
            pc,
            word,
            arrives_at,
            fetch_history,
            rd_phys: None,
            serializing: false,
            memory_barrier: false,
            gate: CommitGate::Open,
            completion: Completion::Pending,
            commit: None,
            fault: None,
            effect: None,
            training: None,
            sync_id: None,
            exit_code: None,
            service: None,
            clock: None,
        }
    }
}

#[derive(Default)]
pub(super) struct ReorderBuffer {
    next: u64,
    live: BTreeMap<u64, DynInst>,
    invalid: VecDeque<(u64, bool)>,
    marked: BTreeSet<u64>,
    completions: TimeBuffer<u64>,
}

impl std::ops::Index<&u64> for ReorderBuffer {
    type Output = DynInst;
    fn index(&self, seq: &u64) -> &DynInst {
        &self.live[seq]
    }
}

impl ReorderBuffer {
    pub(super) fn next_seq(&self) -> u64 {
        self.next
    }
    pub(super) fn insert(&mut self, entry: DynInst) -> u64 {
        let seq = self.next;
        self.next = self
            .next
            .checked_add(1)
            .expect("dynamic instruction sequence exhausted");
        self.live.insert(seq, entry);
        seq
    }
    pub(super) fn get(&self, seq: &u64) -> Option<&DynInst> {
        self.live.get(seq)
    }
    pub(super) fn get_mut(&mut self, seq: &u64) -> Option<&mut DynInst> {
        self.live.get_mut(seq)
    }
    pub(super) fn contains_key(&self, seq: &u64) -> bool {
        self.live.contains_key(seq)
    }
    pub(super) fn values(&self) -> impl Iterator<Item = &DynInst> {
        self.live.values()
    }
    pub(super) fn slots_used(&self) -> usize {
        self.live.len() + self.invalid.len() + self.marked.len()
    }
    pub(super) fn resident(&self, at: u64) -> usize {
        self.slots_used()
            - self
                .live
                .values()
                .rev()
                .take_while(|e| e.arrives_at > at)
                .count()
            - self.invalid.iter().filter(|(_, arrived)| !arrived).count()
    }
    fn marked_head(&self) -> bool {
        self.marked.first().is_some_and(|marked| {
            self.live
                .first_key_value()
                .is_none_or(|(id, _)| marked < id)
        })
    }
    pub(super) fn head(&self, at: u64) -> Option<u64> {
        let (&seq, inst) = self.live.first_key_value()?;
        (inst.arrives_at <= at && !self.marked_head()).then_some(seq)
    }
    pub(super) fn take_head(&mut self, at: u64) -> Option<(u64, DynInst)> {
        self.head(at)?;
        self.live.pop_first()
    }
    pub(super) fn restore_head(&mut self, seq: u64, inst: DynInst) {
        debug_assert!(self.live.first_key_value().is_none_or(|(&id, _)| id > seq));
        self.live.insert(seq, inst);
    }
    pub(super) fn skip_marked(&mut self) -> bool {
        self.marked_head() && self.marked.pop_first().is_some()
    }
    pub(super) fn complete(&mut self, seq: u64, at: u64, due: u64) -> Option<&mut DynInst> {
        let entry = self.live.get_mut(&seq)?;
        if !entry.awaiting_writeback() {
            return None;
        }
        if due <= at {
            entry.make_ready();
        } else {
            entry.completion = Completion::WrittenBack;
            self.completions.send(due, seq);
        }
        Some(entry)
    }
    pub(super) fn advance(&mut self, at: u64) {
        while let Some(seq) = self.completions.pop_ready(at) {
            self.live
                .get_mut(&seq)
                .expect("live completion")
                .make_ready();
        }
    }
    pub(super) fn invalidate(&mut self, first: u64, at: u64) -> impl Iterator<Item = u64> + '_ {
        self.completions.retain(|&seq| seq < first);
        let start = self.invalid.len();
        while self
            .live
            .last_key_value()
            .is_some_and(|(&seq, _)| seq >= first)
        {
            let (seq, inst) = self.live.pop_last().unwrap();
            self.invalid.push_back((seq, inst.arrives_at <= at));
        }
        self.invalid.range(start..).map(|&(seq, _)| seq)
    }
    pub(super) fn squashing(&self) -> bool {
        !self.invalid.is_empty()
    }
    pub(super) fn pending_squashes(&self) -> usize {
        self.invalid.len()
    }
    pub(super) fn reclaim(&mut self) -> Option<u64> {
        let (seq, arrived) = self.invalid.pop_front()?;
        if arrived {
            self.marked.insert(seq);
        }
        Some(seq)
    }
    pub(super) fn is_empty(&self) -> bool {
        self.slots_used() == 0 && self.completions.is_empty()
    }
    pub(super) fn clear(&mut self) {
        debug_assert!(self.marked.is_empty() && self.invalid.is_empty());
        self.live.clear();
        self.completions.clear();
    }
    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.live.len()
    }
    #[cfg(test)]
    pub(super) fn sequences(&self) -> Vec<u64> {
        self.live.keys().copied().collect()
    }
    #[cfg(test)]
    pub(super) fn start_at(&mut self, seq: u64) {
        assert!(self.is_empty());
        self.next = seq;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duplicate_writeback_cannot_advance_commit_visibility() {
        let mut rob = ReorderBuffer::default();
        let seq = rob.insert(DynInst::new(0, 0x13, 1, HistoryMark::default()));
        assert!(rob.complete(seq, 1, 5).is_some());
        assert!(rob.complete(seq, 2, 2).is_none());
        rob.advance(4);
        assert!(!rob[&seq].ready());
        rob.advance(5);
        assert!(rob[&seq].ready());
        assert!(rob.complete(seq, 6, 8).is_none());
    }

    #[test]
    fn only_live_arrivals_can_complete_or_retire() {
        let mut rob = ReorderBuffer::default();
        let make = |due| DynInst::new(0, 0x13, due, HistoryMark::default());
        let first = rob.insert(make(2));
        let second = rob.insert(make(3));
        let last = rob.insert(make(5));
        assert_eq!(rob.head(1), None);
        assert_eq!(rob.head(2), Some(first));
        rob.complete(first, 2, 4).unwrap();
        rob.complete(second, 3, 5).unwrap();
        assert_eq!(
            rob.invalidate(second, 3).collect::<Vec<_>>(),
            [last, second]
        );
        assert_eq!((rob.slots_used(), rob.resident(3)), (3, 2));
        assert!(rob.complete(last, 3, 4).is_none());
        assert_eq!(rob.reclaim(), Some(last));
        assert_eq!(rob.slots_used(), 2);
        assert_eq!(rob.reclaim(), Some(second));
        rob.advance(5);
        assert!(!rob.skip_marked());
        assert!(rob.take_head(5).unwrap().1.ready());
        assert!(rob.skip_marked());
        assert!(rob.is_empty());
    }
}
