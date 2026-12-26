use super::speculation::LocalHistory;
use super::{
    DirectionDecision, DirectionPredictor, DirectionState, PredictionContext, trained_counter,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(super) struct Tournament {
    pub(super) entries: usize,
    local_history: BTreeMap<usize, usize>,
    local: BTreeMap<usize, u8>,
    global: BTreeMap<usize, u8>,
    chooser: BTreeMap<usize, u8>,
}

impl Tournament {
    pub(super) fn new(entries: usize) -> Self {
        Self {
            entries,
            ..Self::default()
        }
    }

    fn local_entries(&self) -> usize {
        self.entries.min(2048)
    }

    pub(super) fn valid(&self) -> bool {
        let size = self.local_entries();
        self.local_history
            .iter()
            .all(|(&index, &history)| index < size && history < size)
            && self
                .local
                .iter()
                .all(|(&index, &value)| index < size && value <= 3)
            && [&self.global, &self.chooser].iter().all(|table| {
                table
                    .iter()
                    .all(|(&index, &value)| index < self.entries && value <= 3)
            })
    }
}

fn update(table: &mut BTreeMap<usize, u8>, index: usize, taken: bool) {
    let counter = table.entry(index).or_default();
    *counter = trained_counter(*counter, taken);
}

impl DirectionPredictor for Tournament {
    fn predict(&self, pc: u64, history: u64) -> DirectionDecision {
        if self.entries == 0 {
            return DirectionDecision {
                taken: None,
                context: PredictionContext::None,
            };
        }
        let slot = pc as usize % self.local_entries();
        let local = *self.local_history.get(&slot).unwrap_or(&0);
        let global = (history % self.entries as u64) as usize;
        let local_taken = *self.local.get(&local).unwrap_or(&0) >= 2;
        let global_taken = *self.global.get(&global).unwrap_or(&0) >= 2;
        let use_global = *self.chooser.get(&global).unwrap_or(&0) >= 2;
        DirectionDecision {
            taken: Some(if use_global {
                global_taken
            } else {
                local_taken
            }),
            context: PredictionContext::Tournament {
                local,
                global,
                local_taken,
                global_taken,
            },
        }
    }

    fn train(&mut self, _: u64, taken: bool, context: PredictionContext) {
        let PredictionContext::Tournament {
            local,
            global,
            local_taken,
            global_taken,
        } = context
        else {
            return;
        };
        let size = self.local_entries();
        if local >= size || global >= self.entries {
            return;
        }
        if local_taken != global_taken {
            update(&mut self.chooser, global, global_taken == taken);
        }
        update(&mut self.local, local, taken);
        update(&mut self.global, global, taken);
    }

    fn advance_local(&mut self, pc: u64, taken: bool) -> Option<LocalHistory> {
        let size = self.local_entries();
        let slot = (pc as usize).checked_rem(size)?;
        let previous = self.local_history.get(&slot).copied();
        let next = ((previous.unwrap_or_default() << 1) | usize::from(taken)) % size;
        self.local_history.insert(slot, next);
        Some(LocalHistory { slot, previous })
    }

    fn restore_local(&mut self, history: LocalHistory) {
        if let Some(previous) = history.previous {
            self.local_history.insert(history.slot, previous);
        } else {
            self.local_history.remove(&history.slot);
        }
    }

    fn reset(&mut self) {
        *self = Self::new(self.entries);
    }

    fn state(&self) -> DirectionState {
        DirectionState::Tournament(self.clone())
    }
}
