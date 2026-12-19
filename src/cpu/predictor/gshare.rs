use super::{
    DirectionDecision, DirectionPredictor, DirectionState, PredictionContext, WEAKLY_NOT_TAKEN,
    trained_counter,
};
use std::collections::BTreeMap;

pub(super) struct Gshare {
    entries: usize,
    counters: BTreeMap<usize, u8>,
}

impl Gshare {
    pub(super) fn new(entries: usize) -> Self {
        Self {
            entries,
            counters: BTreeMap::new(),
        }
    }

    pub(super) fn from_state(entries: usize, counters: BTreeMap<usize, u8>) -> Self {
        Self { entries, counters }
    }

    fn index(&self, pc: u64, history: u64) -> Option<usize> {
        (self.entries != 0).then(|| (((pc >> 2) ^ history) % self.entries as u64) as usize)
    }
}

impl DirectionPredictor for Gshare {
    fn predict(&self, pc: u64, history: u64) -> DirectionDecision {
        let Some(index) = self.index(pc, history) else {
            return DirectionDecision {
                taken: None,
                context: PredictionContext::None,
            };
        };
        DirectionDecision {
            taken: Some(*self.counters.get(&index).unwrap_or(&WEAKLY_NOT_TAKEN) >= 2),
            context: PredictionContext::Table { index: Some(index) },
        }
    }

    fn train(&mut self, _: u64, taken: bool, context: PredictionContext) {
        let PredictionContext::Table { index: Some(index) } = context else {
            return;
        };
        if index >= self.entries {
            return;
        }
        let counter = self.counters.entry(index).or_insert(WEAKLY_NOT_TAKEN);
        *counter = trained_counter(*counter, taken);
    }

    fn reset(&mut self) {
        self.counters.clear();
    }

    fn state(&self) -> DirectionState {
        DirectionState::Gshare {
            entries: self.entries,
            counters: self.counters.clone(),
        }
    }
}
