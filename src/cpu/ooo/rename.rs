use super::stages::TimeBuffer;
use std::collections::VecDeque;

type Sources = [Option<usize>; 2];

struct Mapping {
    seq: u64,
    arch: usize,
    old: usize,
    new: usize,
}

#[derive(Default)]
pub(super) struct RenameState {
    speculative: [usize; 32],
    committed: [usize; 32],
    history: VecDeque<Mapping>,
    undo: TimeBuffer<Mapping>,
    returns: TimeBuffer<usize>,
    squashed: Vec<usize>,
    values: Vec<u64>,
    ready: Vec<bool>,
    refs: Vec<usize>,
    free: Vec<usize>,
}

impl RenameState {
    pub(super) fn new(physical: usize, registers: &[u64; 32]) -> Self {
        let identity = std::array::from_fn(|i| i);
        let mut state = Self {
            speculative: identity,
            committed: identity,
            values: vec![0; physical],
            ready: vec![false; physical],
            refs: vec![0; physical],
            free: (32..physical).rev().collect(),
            ..Self::default()
        };
        state.values[1..32].copy_from_slice(&registers[1..]);
        state.ready[..32].fill(true);
        state.refs[..32].fill(1);
        state
    }

    pub(super) fn drained(&self) -> bool {
        self.history.is_empty()
            && self.undo.is_empty()
            && self.returns.is_empty()
            && self.squashed.is_empty()
    }

    pub(super) fn available(&self) -> usize {
        self.free.len()
    }

    pub(super) fn mapping(&self, arch: usize) -> usize {
        self.speculative[arch]
    }

    fn committed(&self, arch: usize) -> usize {
        self.committed[arch]
    }

    pub(super) fn rename(
        &mut self,
        seq: u64,
        sources: Sources,
        destination: Option<usize>,
    ) -> Option<(Sources, Option<usize>)> {
        let destination = destination.filter(|&reg| reg != 0);
        if destination.is_some() && self.available() == 0 {
            return None;
        }
        let sources =
            sources.map(|source| source.filter(|&reg| reg != 0).map(|reg| self.mapping(reg)));
        for phys in sources.into_iter().flatten() {
            self.refs[phys] += 1;
        }
        let destination = destination.map(|arch| {
            let new = self.free.pop().unwrap();
            self.ready[new] = false;
            self.values[new] = 0;
            self.refs[new] = 1;
            let old = std::mem::replace(&mut self.speculative[arch], new);
            self.history.push_back(Mapping {
                seq,
                arch,
                old,
                new,
            });
            new
        });
        Some((sources, destination))
    }

    pub(super) fn ready(&self) -> &[bool] {
        &self.ready
    }

    pub(super) fn read_sources(&self, sources: Sources) -> [u64; 2] {
        sources.map(|source| source.map_or(0, |phys| self.values[phys]))
    }

    pub(super) fn writeback(&mut self, phys: usize, value: u64) {
        self.values[phys] = value;
        self.ready[phys] = true;
    }

    pub(super) fn release_sources(&mut self, sources: Sources) {
        for source in sources.into_iter().flatten() {
            self.release(source);
        }
    }

    fn release(&mut self, phys: usize) {
        debug_assert!(self.refs[phys] > 0);
        self.refs[phys] -= 1;
        if self.refs[phys] == 0 {
            self.free.push(phys);
        }
    }

    pub(super) fn commit(&mut self, seq: u64, due: Option<u64>) {
        if self.history.front().is_none_or(|entry| entry.seq != seq) {
            return;
        }
        let mapping = self.history.pop_front().unwrap();
        let old = self.committed(mapping.arch);
        debug_assert_eq!(old, mapping.old);
        self.committed[mapping.arch] = mapping.new;
        if let Some(due) = due {
            self.returns.send(due, old);
        } else {
            self.release(old);
        }
    }

    pub(super) fn squash(&mut self, seq: u64, due: Option<u64>) {
        if self.history.back().is_none_or(|entry| entry.seq != seq) {
            return;
        }
        let mapping = self.history.pop_back().unwrap();
        if let Some(due) = due {
            self.squashed.push(mapping.new);
            self.undo.send(due, mapping);
        } else {
            self.restore(&mapping);
            self.release(mapping.new);
        }
    }

    fn restore(&mut self, mapping: &Mapping) {
        debug_assert_eq!(self.mapping(mapping.arch), mapping.new);
        self.speculative[mapping.arch] = mapping.old;
    }

    pub(super) fn rollback(&mut self, at: u64) {
        while let Some(mapping) = self.undo.pop_ready(at) {
            self.restore(&mapping);
        }
    }

    pub(super) fn finish_squash(&mut self, due: u64) {
        for phys in self.squashed.drain(..) {
            self.returns.send(due, phys);
        }
    }

    pub(super) fn return_registers(&mut self, at: u64) {
        while let Some(phys) = self.returns.pop_ready(at) {
            self.release(phys);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rollback_restores_committed_writer_and_protects_outstanding_reads() {
        let mut state = RenameState::new(34, &[0; 32]);
        let (_, first) = state.rename(2, [None; 2], Some(1)).unwrap();
        let first = first.unwrap();
        assert!(!state.ready()[first]);
        state.writeback(first, 17);
        let (sources, second) = state.rename(4, [Some(1); 2], Some(1)).unwrap();
        assert_eq!(state.read_sources(sources), [17, 17]);
        state.commit(2, Some(8));
        assert_eq!(state.committed(1), first);
        assert_eq!(state.mapping(1), second.unwrap());
        assert!(state.rename(5, [Some(1); 2], Some(2)).is_none());
        let (pending, _) = state.rename(5, [Some(1), Some(0)], None).unwrap();
        assert_eq!(pending, [second, None]);
        state.squash(5, Some(7));
        state.squash(4, Some(7));
        state.finish_squash(9);
        state.rollback(6);
        assert_eq!(state.mapping(1), second.unwrap());
        state.rollback(7);
        assert_eq!(state.mapping(1), first);
        state.return_registers(7);
        assert_eq!(state.available(), 0);
        state.return_registers(9);
        assert_eq!(state.available(), 1);
        state.release_sources(pending);
        let (_, replacement) = state.rename(6, [None; 2], Some(1)).unwrap();
        state.writeback(replacement.unwrap(), 23);
        state.commit(6, None);
        assert_eq!(state.available(), 1);
        assert_eq!(state.read_sources(sources), [17, 17]);
        state.release_sources(sources);
        assert_eq!(state.available(), 2);
        assert!(state.drained());
    }
}
