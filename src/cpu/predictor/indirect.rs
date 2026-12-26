use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, VecDeque};

const PATH_LENGTH: usize = 3;
const SPECULATIVE_LENGTH: usize = 256;
const HISTORY_MASK: u16 = (1 << 13) - 1;

#[derive(Default, Serialize, Deserialize)]
struct Way {
    tag: u16,
    target: Option<u64>,
}

#[derive(Default, Serialize, Deserialize)]
pub(super) struct SimpleIndirectPredictor {
    history: u16,
    path: VecDeque<u64>,
    sets: BTreeMap<u8, [Way; 2]>,
    replacement: u64,
}

impl SimpleIndirectPredictor {
    pub(super) fn valid(&self) -> bool {
        self.history <= HISTORY_MASK
            && self.path.len() < PATH_LENGTH + SPECULATIVE_LENGTH
            && self.sets.values().all(|set| {
                set.iter().all(|way| way.target.is_some() || way.tag == 0)
                    && (set[0].target.is_none()
                        || set[1].target.is_none()
                        || set[0].tag != set[1].tag)
            })
    }

    fn index(&self, pc: u64) -> u8 {
        let mut hash = pc ^ u64::from(self.history);
        for (position, target) in self.path.iter().rev().take(PATH_LENGTH).enumerate() {
            hash ^= target >> (position * (u8::BITS as usize / PATH_LENGTH));
        }
        hash as u8
    }

    pub(super) fn lookup(&self, pc: u64) -> Option<u64> {
        self.sets
            .get(&self.index(pc))?
            .iter()
            .find_map(|way| way.target.filter(|_| way.tag == pc as u16))
    }

    pub(super) fn record(&mut self, pc: u64, target: u64) {
        let index = self.index(pc);
        let set = self.sets.entry(index).or_default();
        let tag = pc as u16;
        let slot = set
            .iter()
            .position(|way| way.tag == tag)
            .unwrap_or_else(|| next_way(&mut self.replacement));
        set[slot] = Way {
            tag,
            target: Some(target),
        };
    }

    pub(super) fn advance(&mut self, taken: bool, target: Option<u64>) -> u16 {
        let previous = self.history;
        self.history = ((previous << 1) | u16::from(taken)) & HISTORY_MASK;
        if let Some(target) = target {
            self.path.push_back(target);
        }
        previous
    }

    pub(super) fn rewind(&mut self, history: u16, indirect: bool) {
        self.history = history;
        if indirect {
            self.path.pop_back();
        }
    }

    pub(super) fn commit(&mut self) {
        while self.path.len() >= PATH_LENGTH + SPECULATIVE_LENGTH {
            self.path.pop_front();
        }
    }
}

fn next_way(state: &mut u64) -> usize {
    *state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut value = *state;
    value = (value ^ (value >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    value = (value ^ (value >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    ((value ^ (value >> 31)) & 1) as usize
}
