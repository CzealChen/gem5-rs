use crate::riscv::ReturnStackAction;

#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
pub(super) struct Prediction {
    pub next: u64,
    pub taken: bool,
    pub hit: bool,
    pub ras: bool,
    pub direction_index: Option<usize>,
}

#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
struct Entry {
    pc: u64,
    target: u64,
    counter: u8,
    conditional: bool,
    returning: bool,
}

#[derive(serde::Serialize, serde::Deserialize)]
pub(super) struct Predictor {
    capacity: usize,
    direction_entries: usize,
    directions: std::collections::BTreeMap<usize, u8>,
    history: u64,
    history_mask: u64,
    return_stack_entries: usize,
    return_stack: std::collections::VecDeque<u64>,
    entries: std::collections::BTreeMap<usize, Entry>,
}

const WEAKLY_NOT_TAKEN: u8 = 1;

fn trained_counter(counter: u8, taken: bool) -> u8 {
    if taken {
        (counter + 1).min(3)
    } else {
        counter.saturating_sub(1)
    }
}

impl Predictor {
    pub fn new(
        entries: usize,
        direction_entries: usize,
        history_bits: u8,
        return_stack_entries: usize,
    ) -> Self {
        Self {
            capacity: entries,
            direction_entries,
            directions: Default::default(),
            history: 0,
            return_stack_entries,
            return_stack: Default::default(),
            history_mask: (1u64 << history_bits) - 1,
            entries: Default::default(),
        }
    }

    pub fn lookup(&self, pc: u64) -> Prediction {
        let entry = (pc >> 2)
            .checked_rem(self.capacity as u64)
            .and_then(|index| self.entries.get(&(index as usize)).copied())
            .filter(|entry| entry.pc == pc);
        let direction_index = ((pc >> 2) ^ self.history)
            .checked_rem(self.direction_entries as u64)
            .map(|i| i as usize);
        let taken = entry.filter(|entry| {
            !entry.conditional
                || direction_index.map_or(entry.counter, |index| {
                    *self.directions.get(&index).unwrap_or(&WEAKLY_NOT_TAKEN)
                }) >= 2
        });
        let returned = taken
            .filter(|entry| entry.returning)
            .and_then(|_| self.return_stack.back().copied());
        Prediction {
            next: returned
                .unwrap_or_else(|| taken.map_or(pc.wrapping_add(4), |entry| entry.target)),
            taken: taken.is_some(),
            hit: entry.is_some(),
            ras: returned.is_some(),
            direction_index,
        }
    }

    pub fn train(
        &mut self,
        pc: u64,
        taken: bool,
        target: u64,
        conditional: bool,
        prediction: Prediction,
        return_action: ReturnStackAction,
    ) {
        let returning = matches!(
            return_action,
            ReturnStackAction::Pop | ReturnStackAction::PopPush
        );
        if returning {
            self.return_stack.pop_back();
        }
        if self.return_stack_entries != 0
            && matches!(
                return_action,
                ReturnStackAction::Push | ReturnStackAction::PopPush
            )
        {
            if self.return_stack.len() == self.return_stack_entries {
                self.return_stack.pop_front();
            }
            self.return_stack.push_back(pc.wrapping_add(4));
        }
        if conditional {
            if let Some(index) = prediction.direction_index {
                let counter = self.directions.entry(index).or_insert(WEAKLY_NOT_TAKEN);
                *counter = trained_counter(*counter, taken);
            }
            self.history = ((self.history << 1) | u64::from(taken)) & self.history_mask;
        }
        let Some(index) = (pc >> 2).checked_rem(self.capacity as u64) else {
            return;
        };
        let index = index as usize;
        let previous = self.entries.get_mut(&index).filter(|entry| entry.pc == pc);
        if !taken {
            if let Some(entry) = previous {
                entry.counter = trained_counter(entry.counter, false);
            }
            return;
        }
        let counter = if conditional {
            trained_counter(
                previous.map_or(WEAKLY_NOT_TAKEN, |entry| entry.counter),
                true,
            )
        } else {
            3
        };
        self.entries.insert(
            index,
            Entry {
                pc,
                target,
                counter,
                conditional,
                returning,
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn return_stack_predicts_distinct_call_sites_and_only_updates_at_retirement() {
        let mut predictor = Predictor::new(8, 0, 0, 4);
        predictor.train(
            0,
            true,
            64,
            false,
            predictor.lookup(0),
            ReturnStackAction::Push,
        );
        predictor.train(
            64,
            true,
            4,
            false,
            predictor.lookup(64),
            ReturnStackAction::Pop,
        );
        predictor.train(
            8,
            true,
            64,
            false,
            predictor.lookup(8),
            ReturnStackAction::Push,
        );
        assert_eq!(predictor.lookup(64).next, 12);
        assert_eq!(predictor.lookup(64).next, 12);
    }

    #[test]
    fn delayed_training_uses_the_lookup_history_index() {
        let mut predictor = Predictor::new(8, 4, 1, 0);
        let older = predictor.lookup(0);
        let younger = predictor.lookup(4);
        predictor.train(0, true, 16, true, older, ReturnStackAction::None);
        predictor.train(4, false, 20, true, younger, ReturnStackAction::None);
        assert!(predictor.lookup(0).taken);
    }

    #[test]
    fn global_history_learns_alternating_direction_without_future_outcomes() {
        let mut predictor = Predictor::new(8, 4, 1, 0);
        let mut errors = 0;
        for iteration in 0..40 {
            let prediction = predictor.lookup(0);
            let taken = iteration % 2 == 0;
            if iteration >= 8 {
                errors += usize::from(prediction.taken != taken);
            }
            predictor.train(
                0,
                taken,
                16,
                true,
                predictor.lookup(0),
                ReturnStackAction::None,
            );
        }
        assert_eq!(errors, 0);
    }

    #[test]
    fn untaken_alias_does_not_replace_a_trained_target() {
        for directions in [0, 4] {
            let mut predictor = Predictor::new(2, directions, 0, 0);
            predictor.train(
                0,
                true,
                16,
                false,
                predictor.lookup(0),
                ReturnStackAction::None,
            );
            predictor.train(
                8,
                false,
                12,
                true,
                predictor.lookup(8),
                ReturnStackAction::None,
            );
            assert!(!predictor.lookup(8).hit);
            assert_eq!(predictor.lookup(0).next, 16);
        }
    }

    #[test]
    fn tagged_entries_train_on_retirement_and_saturate() {
        let mut predictor = Predictor::new(2, 0, 0, 0);
        let lookup = predictor.lookup(0);
        assert_eq!(lookup.next, 4);
        assert!(!lookup.hit);
        for _ in 0..5 {
            predictor.train(
                0,
                true,
                16,
                true,
                predictor.lookup(0),
                ReturnStackAction::None,
            );
        }
        assert_eq!(predictor.lookup(0).next, 16);
        predictor.train(
            0,
            false,
            16,
            true,
            predictor.lookup(0),
            ReturnStackAction::None,
        );
        assert_eq!(predictor.lookup(0).next, 16);
        predictor.train(
            0,
            false,
            16,
            true,
            predictor.lookup(0),
            ReturnStackAction::None,
        );
        assert_eq!(predictor.lookup(0).next, 4);
        assert!(!predictor.lookup(8).hit);
        predictor.train(
            8,
            true,
            64,
            false,
            predictor.lookup(8),
            ReturnStackAction::None,
        );
        assert!(!predictor.lookup(0).hit);
        assert_eq!(predictor.lookup(8).next, 64);
        predictor.train(
            8,
            true,
            72,
            false,
            predictor.lookup(8),
            ReturnStackAction::None,
        );
        assert_eq!(predictor.lookup(8).next, 72);
    }
}
