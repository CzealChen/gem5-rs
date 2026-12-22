use std::collections::VecDeque;

use crate::cpu::Fault;
use crate::cpu::predictor::Prediction;

#[derive(Clone)]
pub(crate) struct Fetched {
    pub pc: u64,
    pub prediction: Prediction,
    pub word: Result<u32, Fault>,
    pub branch_history: Option<u64>,
    pub history_before: u64,
}

pub(crate) struct FetchBuffer {
    capacity: usize,
    base: u64,
    bytes: VecDeque<u8>,
}

impl FetchBuffer {
    pub(crate) fn new(capacity: usize) -> Self {
        debug_assert!(capacity >= 4);
        Self {
            capacity,
            base: 0,
            bytes: VecDeque::new(),
        }
    }

    pub(crate) fn clear(&mut self) {
        self.bytes.clear();
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    pub(crate) fn fill(&mut self, pc: u64, bytes: &[u8]) -> bool {
        if !self.bytes.is_empty() || bytes.is_empty() || bytes.len() > self.capacity {
            return false;
        }
        self.base = pc;
        self.bytes.extend(bytes);
        true
    }

    pub(crate) fn take_word(&mut self) -> Option<(u64, u32)> {
        if self.bytes.len() < 4 {
            return None;
        }
        let mut word = [0u8; 4];
        for byte in &mut word {
            *byte = self.bytes.pop_front().expect("buffered fetch byte");
        }
        let pc = self.base;
        self.base = self.base.wrapping_add(4);
        Some((pc, u32::from_le_bytes(word)))
    }
}

pub(crate) struct FetchTarget {
    pub instructions: VecDeque<Fetched>,
}

pub(crate) struct FetchTargetQueue {
    entries: VecDeque<FetchTarget>,
    capacity: usize,
}

impl FetchTargetQueue {
    pub(crate) fn new(capacity: usize) -> Self {
        debug_assert!(capacity > 0);
        Self {
            entries: VecDeque::new(),
            capacity,
        }
    }

    pub(crate) fn push(&mut self, target: FetchTarget) -> bool {
        if self.entries.len() >= self.capacity {
            return false;
        }
        self.entries.push_back(target);
        true
    }

    pub(crate) fn front_mut(&mut self) -> Option<&mut FetchTarget> {
        self.entries.front_mut()
    }

    pub(crate) fn remove_empty_front(&mut self) {
        while self
            .entries
            .front()
            .is_some_and(|entry| entry.instructions.is_empty())
        {
            self.entries.pop_front();
        }
    }

    pub(crate) fn has_space(&self) -> bool {
        self.entries.len() < self.capacity
    }

    pub(crate) fn instructions_len(&self) -> usize {
        self.entries
            .iter()
            .map(|entry| entry.instructions.len())
            .sum()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub(crate) fn clear(&mut self) {
        self.entries.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prediction() -> Prediction {
        Prediction {
            next: 0,
            taken: false,
            hit: false,
            ras: false,
            context: Default::default(),
        }
    }

    fn fetched(pc: u64) -> Fetched {
        Fetched {
            pc,
            prediction: prediction(),
            word: Ok(0),
            branch_history: None,
            history_before: 0,
        }
    }

    #[test]
    fn byte_fetch_buffer_tracks_pc_and_respects_capacity() {
        let mut buffer = FetchBuffer::new(8);
        assert!(!buffer.fill(0, &[0; 12]));
        assert!(buffer.fill(0x100, &[1, 0, 0, 0, 2, 0, 0, 0]));
        assert!(!buffer.fill(0, &[0; 4]));
        assert_eq!(buffer.take_word(), Some((0x100, 1)));
        assert_eq!(buffer.take_word(), Some((0x104, 2)));
        assert_eq!(buffer.take_word(), None);
        buffer.clear();
        assert!(buffer.fill(0x200, &[3, 0, 0, 0]));
        assert_eq!(buffer.take_word(), Some((0x200, 3)));
    }

    #[test]
    fn fetch_target_queue_buffers_blocks_and_backpressures() {
        let mut queue = FetchTargetQueue::new(2);
        assert!(queue.push(FetchTarget {
            instructions: VecDeque::from([fetched(0), fetched(4)]),
        }));
        assert!(queue.push(FetchTarget {
            instructions: VecDeque::from([fetched(8)]),
        }));
        assert!(!queue.push(FetchTarget {
            instructions: VecDeque::from([fetched(12)]),
        }));
        assert_eq!(queue.instructions_len(), 3);
        let target = queue.front_mut().unwrap();
        assert_eq!(target.instructions.pop_front().unwrap().pc, 0);
        assert_eq!(target.instructions.pop_front().unwrap().pc, 4);
        queue.remove_empty_front();
        assert_eq!(queue.instructions_len(), 1);
        assert_eq!(queue.front_mut().unwrap().instructions[0].pc, 8);
        queue.clear();
        assert!(queue.is_empty());
    }
}
