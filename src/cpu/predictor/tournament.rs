use super::{
    DirectionDecision, DirectionPredictor, DirectionState, PredictionContext, WEAKLY_NOT_TAKEN,
    trained_counter,
};
use std::collections::BTreeMap;

pub(super) struct Tournament {
    entries: usize,
    bimodal: BTreeMap<usize, u8>,
    gshare: BTreeMap<usize, u8>,
    chooser: BTreeMap<usize, u8>,
}

impl Tournament {
    pub(super) fn new(entries: usize) -> Self {
        Self {
            entries,
            bimodal: BTreeMap::new(),
            gshare: BTreeMap::new(),
            chooser: BTreeMap::new(),
        }
    }

    pub(super) fn from_state(
        entries: usize,
        bimodal: BTreeMap<usize, u8>,
        gshare: BTreeMap<usize, u8>,
        chooser: BTreeMap<usize, u8>,
    ) -> Self {
        Self {
            entries,
            bimodal,
            gshare,
            chooser,
        }
    }

    fn bimodal_index(&self, pc: u64) -> Option<usize> {
        (self.entries != 0).then(|| ((pc >> 2) as usize) % self.entries)
    }

    fn gshare_index(&self, pc: u64, history: u64) -> Option<usize> {
        (self.entries != 0).then(|| (((pc >> 2) ^ history) % self.entries as u64) as usize)
    }

    fn chooser_index(&self, pc: u64) -> Option<usize> {
        self.bimodal_index(pc)
    }
}

impl DirectionPredictor for Tournament {
    fn predict(&self, pc: u64, history: u64) -> DirectionDecision {
        let Some(bimodal) = self.bimodal_index(pc) else {
            return DirectionDecision {
                taken: None,
                context: PredictionContext::None,
            };
        };
        let gshare = self
            .gshare_index(pc, history)
            .expect("tournament table exists");
        let chooser = self.chooser_index(pc).expect("tournament table exists");
        let bimodal_taken = *self.bimodal.get(&bimodal).unwrap_or(&WEAKLY_NOT_TAKEN) >= 2;
        let gshare_taken = *self.gshare.get(&gshare).unwrap_or(&WEAKLY_NOT_TAKEN) >= 2;
        let use_gshare = *self.chooser.get(&chooser).unwrap_or(&WEAKLY_NOT_TAKEN) >= 2;
        DirectionDecision {
            taken: Some(if use_gshare {
                gshare_taken
            } else {
                bimodal_taken
            }),
            context: PredictionContext::Tournament {
                bimodal,
                gshare,
                chooser,
            },
        }
    }

    fn train(&mut self, _: u64, taken: bool, context: PredictionContext) {
        let PredictionContext::Tournament {
            bimodal,
            gshare,
            chooser,
        } = context
        else {
            return;
        };
        if bimodal >= self.entries || gshare >= self.entries || chooser >= self.entries {
            return;
        }
        let bimodal_taken = *self.bimodal.get(&bimodal).unwrap_or(&WEAKLY_NOT_TAKEN) >= 2;
        let gshare_taken = *self.gshare.get(&gshare).unwrap_or(&WEAKLY_NOT_TAKEN) >= 2;
        if bimodal_taken != gshare_taken {
            let counter = self.chooser.entry(chooser).or_insert(WEAKLY_NOT_TAKEN);
            *counter = trained_counter(*counter, gshare_taken == taken);
        }
        let bimodal_counter = self.bimodal.entry(bimodal).or_insert(WEAKLY_NOT_TAKEN);
        *bimodal_counter = trained_counter(*bimodal_counter, taken);
        let gshare_counter = self.gshare.entry(gshare).or_insert(WEAKLY_NOT_TAKEN);
        *gshare_counter = trained_counter(*gshare_counter, taken);
    }

    fn reset(&mut self) {
        self.bimodal.clear();
        self.gshare.clear();
        self.chooser.clear();
    }

    fn state(&self) -> DirectionState {
        DirectionState::Tournament {
            entries: self.entries,
            bimodal: self.bimodal.clone(),
            gshare: self.gshare.clone(),
            chooser: self.chooser.clone(),
        }
    }
}
