#[derive(Clone, Copy)]
pub(super) struct Prediction {
    pub next: u64,
    pub taken: bool,
    pub hit: bool,
}

#[derive(Clone, Copy)]
struct Entry {
    pc: u64,
    target: u64,
    counter: u8,
}

pub(super) struct Predictor {
    capacity: usize,
    entries: std::collections::BTreeMap<usize, Entry>,
}

impl Predictor {
    pub fn new(entries: usize) -> Self {
        Self {
            capacity: entries,
            entries: Default::default(),
        }
    }

    pub fn lookup(&self, pc: u64) -> Prediction {
        let entry = (pc >> 2)
            .checked_rem(self.capacity as u64)
            .and_then(|index| self.entries.get(&(index as usize)).copied())
            .filter(|entry| entry.pc == pc);
        let taken = entry.filter(|entry| entry.counter >= 2);
        Prediction {
            next: taken.map_or(pc.wrapping_add(4), |entry| entry.target),
            taken: taken.is_some(),
            hit: entry.is_some(),
        }
    }

    pub fn train(&mut self, pc: u64, taken: bool, target: u64, conditional: bool) {
        let Some(index) = (pc >> 2).checked_rem(self.capacity as u64) else {
            return;
        };
        let entry = self.entries.entry(index as usize).or_insert(Entry {
            pc,
            target,
            counter: 1,
        });
        if entry.pc != pc {
            *entry = Entry {
                pc,
                target,
                counter: 1,
            };
        }
        if taken {
            entry.target = target;
        }
        entry.counter = if !conditional {
            3
        } else if taken {
            (entry.counter + 1).min(3)
        } else {
            entry.counter.saturating_sub(1)
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tagged_entries_train_on_retirement_and_saturate() {
        let mut predictor = Predictor::new(2);
        let lookup = predictor.lookup(0);
        assert_eq!(lookup.next, 4);
        assert!(!lookup.hit);
        for _ in 0..5 {
            predictor.train(0, true, 16, true);
        }
        assert_eq!(predictor.lookup(0).next, 16);
        predictor.train(0, false, 16, true);
        assert_eq!(predictor.lookup(0).next, 16);
        predictor.train(0, false, 16, true);
        assert_eq!(predictor.lookup(0).next, 4);
        assert!(!predictor.lookup(8).hit);
        predictor.train(8, true, 64, false);
        assert!(!predictor.lookup(0).hit);
        assert_eq!(predictor.lookup(8).next, 64);
        predictor.train(8, true, 72, false);
        assert_eq!(predictor.lookup(8).next, 72);
    }
}
