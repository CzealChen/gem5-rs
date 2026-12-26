mod bimodal;
mod gshare;
mod indirect;
#[cfg(test)]
mod prediction;
mod speculation;
mod tournament;
pub(super) use speculation::HistoryMark;

use crate::riscv::{Class, Decoded, ReturnStackAction};
use indirect::SimpleIndirectPredictor;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::collections::{BTreeMap, VecDeque};

const WEAKLY_NOT_TAKEN: u8 = 1;

pub(super) fn trained_counter(counter: u8, taken: bool) -> u8 {
    if taken {
        (counter + 1).min(3)
    } else {
        counter.saturating_sub(1)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum DirectionPredictorKind {
    Static,
    Bimodal,
    #[default]
    Gshare,
    Tournament,
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
pub(super) enum PredictionContext {
    #[default]
    None,
    Table {
        index: Option<usize>,
    },
    Tournament {
        local: usize,
        global: usize,
        local_taken: bool,
        global_taken: bool,
    },
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub(super) struct Prediction {
    pub next: u64,
    pub taken: bool,
    pub hit: bool,
    pub ras: bool,
    #[serde(default)]
    pub context: PredictionContext,
}

#[derive(Clone, Copy, Debug)]
struct DirectionDecision {
    pub taken: Option<bool>,
    pub context: PredictionContext,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum DirectionState {
    Static,
    Bimodal {
        entries: usize,
        counters: BTreeMap<usize, u8>,
    },
    Gshare {
        entries: usize,
        counters: BTreeMap<usize, u8>,
    },
    Tournament(tournament::Tournament),
}

trait DirectionPredictor: Send {
    fn advance_local(&mut self, _pc: u64, _taken: bool) -> Option<speculation::LocalHistory> {
        None
    }
    fn restore_local(&mut self, _history: speculation::LocalHistory) {
        unreachable!()
    }
    fn predict(&self, pc: u64, history: u64) -> DirectionDecision;
    fn train(&mut self, pc: u64, taken: bool, context: PredictionContext);
    fn reset(&mut self);
    fn state(&self) -> DirectionState;
}

fn build_direction(kind: DirectionPredictorKind, entries: usize) -> Box<dyn DirectionPredictor> {
    match kind {
        DirectionPredictorKind::Static => Box::new(StaticDirection),
        DirectionPredictorKind::Bimodal => Box::new(bimodal::Bimodal::new(entries)),
        DirectionPredictorKind::Gshare => Box::new(gshare::Gshare::new(entries)),
        DirectionPredictorKind::Tournament => Box::new(tournament::Tournament::new(entries)),
    }
}

fn restore_direction(state: DirectionState) -> Box<dyn DirectionPredictor> {
    match state {
        DirectionState::Static => Box::new(StaticDirection),
        DirectionState::Bimodal { entries, counters } => {
            Box::new(bimodal::Bimodal::from_state(entries, counters))
        }
        DirectionState::Gshare { entries, counters } => {
            Box::new(gshare::Gshare::from_state(entries, counters))
        }
        DirectionState::Tournament(state) => Box::new(state),
    }
}

struct StaticDirection;

impl DirectionPredictor for StaticDirection {
    fn predict(&self, _: u64, _: u64) -> DirectionDecision {
        DirectionDecision {
            taken: Some(false),
            context: PredictionContext::None,
        }
    }

    fn train(&mut self, _: u64, _: bool, _: PredictionContext) {}

    fn reset(&mut self) {}

    fn state(&self) -> DirectionState {
        DirectionState::Static
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
struct Entry {
    pc: u64,
    target: u64,
    counter: u8,
    conditional: bool,
    returning: bool,
}

#[derive(Serialize)]
struct PredictorRef<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    indirect: Option<&'a SimpleIndirectPredictor>,
    capacity: usize,
    entries: &'a BTreeMap<usize, Entry>,
    direction: DirectionState,
    history: u64,
    history_mask: u64,
    return_stack_entries: usize,
    return_stack: &'a VecDeque<u64>,
    pending_history: &'a VecDeque<u64>,
}

#[derive(Deserialize)]
struct PredictorSnapshot {
    indirect: Option<SimpleIndirectPredictor>,
    capacity: usize,
    entries: BTreeMap<usize, Entry>,
    direction: DirectionState,
    history: u64,
    history_mask: u64,
    return_stack_entries: usize,
    return_stack: VecDeque<u64>,
    pending_history: VecDeque<u64>,
}

pub(super) struct Predictor {
    indirect: Option<SimpleIndirectPredictor>,
    retired_branches: u64,
    speculation: VecDeque<speculation::Speculation>,
    capacity: usize,
    entries: BTreeMap<usize, Entry>,
    direction: Box<dyn DirectionPredictor>,
    history: u64,
    history_mask: u64,
    return_stack_entries: usize,
    return_stack: VecDeque<u64>,
    pending_history: VecDeque<u64>,
}

fn pops_stack(action: ReturnStackAction) -> bool {
    matches!(action, ReturnStackAction::Pop | ReturnStackAction::PopPush)
}

fn history_mask(history_bits: u8) -> u64 {
    if history_bits == 0 {
        0
    } else if history_bits >= 64 {
        u64::MAX
    } else {
        (1u64 << history_bits) - 1
    }
}

impl Predictor {
    #[cfg(test)]
    pub(super) fn new(
        btb_entries: usize,
        direction_entries: usize,
        history_bits: u8,
        return_stack_entries: usize,
    ) -> Self {
        Self::with_kind(
            DirectionPredictorKind::Gshare,
            btb_entries,
            direction_entries,
            history_bits,
            return_stack_entries,
        )
    }

    pub(super) fn with_kind(
        kind: DirectionPredictorKind,
        btb_entries: usize,
        direction_entries: usize,
        history_bits: u8,
        return_stack_entries: usize,
    ) -> Self {
        Self {
            capacity: btb_entries,
            indirect: None,
            entries: BTreeMap::new(),
            direction: build_direction(kind, direction_entries),
            history: 0,
            history_mask: history_mask(history_bits),
            return_stack_entries,
            return_stack: VecDeque::new(),
            pending_history: VecDeque::new(),
            retired_branches: 0,
            speculation: VecDeque::new(),
        }
    }

    pub(super) fn ooo(
        kind: DirectionPredictorKind,
        btb_entries: usize,
        direction_entries: usize,
        history_bits: u8,
        return_stack_entries: usize,
    ) -> Self {
        Self {
            indirect: Some(SimpleIndirectPredictor::default()),
            ..Self::with_kind(
                kind,
                btb_entries,
                direction_entries,
                history_bits,
                return_stack_entries,
            )
        }
    }

    pub(super) fn matches_ooo_config(
        &self,
        kind: DirectionPredictorKind,
        btb_entries: usize,
        direction_entries: usize,
        history_bits: u8,
        return_stack_entries: usize,
    ) -> bool {
        self.indirect.is_some()
            && self.matches_config(
                kind,
                btb_entries,
                direction_entries,
                history_bits,
                return_stack_entries,
            )
    }

    pub(super) fn matches_config(
        &self,
        kind: DirectionPredictorKind,
        btb_entries: usize,
        direction_entries: usize,
        history_bits: u8,
        return_stack_entries: usize,
    ) -> bool {
        self.capacity == btb_entries
            && self.history_mask == history_mask(history_bits)
            && self.return_stack_entries == return_stack_entries
            && match (kind, self.direction.state()) {
                (DirectionPredictorKind::Static, DirectionState::Static) => true,
                (DirectionPredictorKind::Bimodal, DirectionState::Bimodal { entries, .. })
                | (DirectionPredictorKind::Gshare, DirectionState::Gshare { entries, .. }) => {
                    entries == direction_entries
                }
                (DirectionPredictorKind::Tournament, DirectionState::Tournament(state)) => {
                    state.entries == direction_entries
                }
                _ => false,
            }
    }

    fn index_pc(&self, pc: u64) -> u64 {
        if self.indirect.is_some() { pc } else { pc >> 2 }
    }

    fn btb_key(&self, pc: u64) -> Option<(usize, u64)> {
        let size = self.capacity as u64;
        let index = self.index_pc(pc).checked_rem(size)? as usize;
        let tag = if self.indirect.is_some() {
            (pc / size) & 0xffff
        } else {
            pc
        };
        Some((index, tag))
    }

    pub(super) fn lookup(&self, pc: u64) -> Prediction {
        self.predict(pc, None)
    }

    pub(super) fn lookup_decoded(&self, pc: u64, inst: &Decoded) -> Prediction {
        self.predict(pc, Some(inst))
    }

    fn predict(&self, pc: u64, inst: Option<&Decoded>) -> Prediction {
        let entry = self.btb_key(pc).and_then(|(index, tag)| {
            self.entries
                .get(&index)
                .copied()
                .filter(|entry| entry.pc == tag)
        });
        let decision = self.direction.predict(self.index_pc(pc), self.history);
        let (conditional, returning) = match inst {
            Some(inst) => (
                inst.class == Class::Branch,
                pops_stack(inst.return_stack_action()),
            ),
            None => (
                entry.is_some_and(|e| e.conditional),
                entry.is_some_and(|e| e.returning),
            ),
        };
        let returned = if returning {
            self.return_stack.back().copied()
        } else {
            None
        };
        let indirect = inst
            .filter(|i| i.class == Class::Jalr && !returning)
            .and_then(|_| self.indirect.as_ref()?.lookup(pc));
        let btb = entry.filter(|e| {
            inst.is_none_or(|i| i.class.control())
                && (!conditional || decision.taken.unwrap_or(e.counter >= 2))
        });
        let target = returned.or(indirect).or_else(|| btb.map(|e| e.target));
        Prediction {
            next: target.unwrap_or_else(|| pc.wrapping_add(4)),
            taken: target.is_some(),
            hit: entry.is_some(),
            ras: returned.is_some(),
            context: decision.context,
        }
    }

    pub(super) fn train(
        &mut self,
        pc: u64,
        taken: bool,
        target: u64,
        conditional: bool,
        prediction: Prediction,
        return_action: ReturnStackAction,
    ) {
        if conditional && self.pending_history.pop_front().is_none() {
            self.update_history(taken);
        }
        self.train_without_history(pc, taken, target, conditional, prediction, return_action);
    }

    pub(super) fn train_without_history(
        &mut self,
        pc: u64,
        taken: bool,
        target: u64,
        conditional: bool,
        prediction: Prediction,
        return_action: ReturnStackAction,
    ) {
        self.update_stack(pc, return_action);
        if conditional {
            self.direction.advance_local(self.index_pc(pc), taken);
            self.direction.train(pc, taken, prediction.context);
        }
        self.update_btb(pc, taken, target, conditional, return_action);
    }

    fn update_btb(
        &mut self,
        pc: u64,
        taken: bool,
        target: u64,
        conditional: bool,
        return_action: ReturnStackAction,
    ) {
        let returning = pops_stack(return_action);
        let Some((index, pc)) = self.btb_key(pc) else {
            return;
        };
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

    fn update_history(&mut self, taken: bool) {
        self.history = ((self.history << 1) | u64::from(taken)) & self.history_mask;
    }

    pub(super) fn history_value(&self) -> u64 {
        self.history
    }

    pub(super) fn restore_history(&mut self, history: u64) {
        self.history = history & self.history_mask;
    }

    pub(super) fn advance_history(&self, history: u64, taken: bool) -> u64 {
        ((history << 1) | u64::from(taken)) & self.history_mask
    }

    #[cfg(test)]
    pub(super) fn speculate_branch(&mut self, taken: bool) -> u64 {
        let previous = self.history;
        self.update_history(taken);
        previous
    }

    pub(super) fn speculate_history(&mut self, taken: bool) {
        self.pending_history.push_back(self.history);
        self.update_history(taken);
    }

    pub(super) fn rollback_history(&mut self) {
        if let Some(history) = self.pending_history.pop_front() {
            self.history = history;
        }
        self.pending_history.clear();
    }

    pub(super) fn reset(&mut self) {
        if let Some(indirect) = &mut self.indirect {
            *indirect = SimpleIndirectPredictor::default();
        }
        self.speculation.clear();
        self.retired_branches = 0;
        self.entries.clear();
        self.direction.reset();
        self.history = 0;
        self.return_stack.clear();
        self.pending_history.clear();
    }
}

impl Serialize for Predictor {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        PredictorRef {
            indirect: self.indirect.as_ref(),
            capacity: self.capacity,
            entries: &self.entries,
            direction: self.direction.state(),
            history: self.history,
            history_mask: self.history_mask,
            return_stack_entries: self.return_stack_entries,
            return_stack: &self.return_stack,
            pending_history: &self.pending_history,
        }
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for Predictor {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let snapshot = PredictorSnapshot::deserialize(deserializer)?;
        let mask = snapshot.history_mask;
        if mask & mask.wrapping_add(1) != 0
            || snapshot.history > mask
            || snapshot
                .pending_history
                .iter()
                .any(|&history| history > mask)
        {
            return Err(serde::de::Error::custom("invalid predictor history"));
        }
        if let Some(indirect) = &snapshot.indirect
            && (!indirect.valid()
                || !snapshot.pending_history.is_empty()
                || snapshot.return_stack.len() > snapshot.return_stack_entries
                || snapshot.entries.iter().any(|(&index, entry)| {
                    index >= snapshot.capacity || entry.pc > 0xffff || entry.counter > 3
                }))
        {
            return Err(serde::de::Error::custom("invalid OOO predictor state"));
        }
        if let DirectionState::Tournament(state) = &snapshot.direction
            && !state.valid()
        {
            return Err(serde::de::Error::custom(
                "invalid tournament predictor state",
            ));
        }
        Ok(Self {
            capacity: snapshot.capacity,
            indirect: snapshot.indirect,
            entries: snapshot.entries,
            direction: restore_direction(snapshot.direction),
            history: snapshot.history,
            history_mask: snapshot.history_mask,
            return_stack_entries: snapshot.return_stack_entries,
            return_stack: snapshot.return_stack,
            pending_history: snapshot.pending_history,
            retired_branches: 0,
            speculation: VecDeque::new(),
        })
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

    #[test]
    fn direction_predictor_kinds_learn_and_reset() {
        for kind in [
            DirectionPredictorKind::Bimodal,
            DirectionPredictorKind::Gshare,
            DirectionPredictorKind::Tournament,
        ] {
            let mut predictor = Predictor::with_kind(kind, 8, 4, 2, 0);
            for _ in 0..6 {
                predictor.train(
                    0,
                    true,
                    16,
                    true,
                    predictor.lookup(0),
                    ReturnStackAction::None,
                );
            }
            assert!(predictor.lookup(0).taken, "{kind:?}");
            predictor.reset();
            assert!(!predictor.lookup(0).taken, "{kind:?}");
        }
    }

    #[test]
    fn predictor_state_round_trips_for_every_kind() {
        for kind in [
            DirectionPredictorKind::Static,
            DirectionPredictorKind::Bimodal,
            DirectionPredictorKind::Gshare,
            DirectionPredictorKind::Tournament,
        ] {
            let mut predictor = Predictor::with_kind(kind, 8, 4, 2, 2);
            predictor.train(
                0,
                true,
                16,
                true,
                predictor.lookup(0),
                ReturnStackAction::None,
            );
            predictor.train(
                4,
                false,
                20,
                true,
                predictor.lookup(4),
                ReturnStackAction::None,
            );
            let encoded = serde_json::to_string(&predictor).unwrap();
            let restored: Predictor = serde_json::from_str(&encoded).unwrap();
            assert_eq!(restored.lookup(0).next, predictor.lookup(0).next);
            assert_eq!(restored.lookup(4).taken, predictor.lookup(4).taken);
            assert_eq!(restored.return_stack, predictor.return_stack);
            assert_eq!(restored.history, predictor.history);
        }
    }

    #[test]
    fn tournament_indexes_local_counters_by_per_pc_history() {
        let mut p = Predictor::with_kind(DirectionPredictorKind::Tournament, 4096, 8192, 13, 16);
        for (pc, taken) in [(4, true), (8, false), (4, false)] {
            p.train(pc, taken, 128, true, p.lookup(pc), ReturnStackAction::None);
        }
        let saved = serde_json::to_value(&p).unwrap();
        let state = &saved["direction"]["tournament"];
        assert_eq!(state["local_history"]["1"], 2);
        assert_eq!(state["local"]["0"], 0);
        assert_eq!(state["local"]["1"], 0);
        assert_eq!(state["global"]["0"], 1);
        assert_eq!(state["global"]["1"], 0);
        assert_eq!(state["global"]["2"], 0);
        let mut restored: Predictor = serde_json::from_value(saved).unwrap();
        for _ in 0..15 {
            let pc = 4 + 2048 * 4;
            restored.train(
                pc,
                true,
                64,
                true,
                restored.lookup(pc),
                ReturnStackAction::None,
            );
        }
        let state = serde_json::to_value(&restored).unwrap();
        let state = &state["direction"]["tournament"];
        assert_eq!(state["local_history"]["1"], 2047);
        assert_eq!(state["local"]["2047"], 3);
        assert_eq!(state["global"]["8191"], 2);
    }

    #[test]
    fn direction_repair_preserves_younger_marks_and_stack_operations() {
        let mut p = Predictor::with_kind(DirectionPredictorKind::Tournament, 64, 8, 3, 1);
        p.train_without_history(64, true, 4, false, p.lookup(64), ReturnStackAction::Pop);
        let first = p.history_mark();
        p.speculate_control(4, false, true, ReturnStackAction::None);
        let younger = p.history_mark();
        p.speculate_control(36, false, true, ReturnStackAction::None);
        p.speculate_control(8, true, false, ReturnStackAction::Push);
        p.correct_direction(first, true);
        assert_eq!(p.history_value(), 5);
        assert_eq!(p.lookup(64).next, 12);
        assert!(matches!(
            p.lookup(4).context,
            PredictionContext::Tournament { local: 2, .. }
        ));
        p.rewind(younger);
        assert_eq!(p.history_value(), 1);
        assert!(!p.lookup(64).ras);
        assert!(matches!(
            p.lookup(4).context,
            PredictionContext::Tournament { local: 1, .. }
        ));
    }

    #[test]
    fn speculative_local_history_rewinds_aliases_and_survives_retirement() {
        let mut p = Predictor::with_kind(DirectionPredictorKind::Tournament, 64, 8, 3, 0);
        let local = |p: &Predictor| match p.lookup(4).context {
            PredictionContext::Tournament { local, .. } => local,
            _ => panic!(),
        };
        let prediction = p.lookup(4);
        p.speculate_control(4, true, true, ReturnStackAction::None);
        assert_eq!(local(&p), 1);
        let mark = p.history_mark();
        p.speculate_control(36, false, true, ReturnStackAction::None);
        assert_eq!(local(&p), 2);
        p.retire_control(4, true, 32, true, prediction, ReturnStackAction::None);
        assert_eq!(local(&p), 2);
        p.rewind(mark);
        assert_eq!(local(&p), 1);
        assert_eq!(p.history_value(), 1);
        assert!(p.speculation_empty());
    }

    #[test]
    fn tournament_uses_lookup_votes_even_when_training_is_delayed() {
        let mut p = Predictor::with_kind(DirectionPredictorKind::Tournament, 64, 8192, 13, 0);
        for _ in 0..2 {
            p.train_without_history(4, true, 64, true, p.lookup(4), ReturnStackAction::None);
        }
        let pending = p.lookup(4);
        assert!(!pending.taken);
        for _ in 0..3 {
            p.train_without_history(4, true, 64, true, pending, ReturnStackAction::None);
        }
        let state = serde_json::to_value(&p).unwrap();
        let tables = &state["direction"]["tournament"];
        assert_eq!(tables["chooser"]["0"], 3);
        assert_eq!(tables["local"]["3"], 3);
        assert_eq!(tables["local_history"]["1"], 31);
        assert!(p.lookup(4).taken);
        let mut restored: Predictor = serde_json::from_value(state).unwrap();
        assert!(restored.lookup(4).taken);
        restored.restore_history(1);
        assert!(!restored.lookup(4).taken);
        restored.reset();
        assert!(!restored.lookup(4).taken);
    }

    #[test]
    fn tournament_snapshot_checks_configuration_and_history_bounds() {
        let kind = DirectionPredictorKind::Tournament;
        let p = Predictor::with_kind(kind, 64, 8192, 13, 16);
        assert!(p.matches_config(kind, 64, 8192, 13, 16));
        assert!(!p.matches_config(kind, 64, 4096, 13, 16));
        assert!(!p.matches_config(DirectionPredictorKind::Gshare, 64, 8192, 13, 16));
        for (field, value) in [
            ("history", serde_json::json!(8192)),
            ("pending_history", serde_json::json!([8192])),
            ("history_mask", serde_json::json!(5)),
        ] {
            let mut saved = serde_json::to_value(&p).unwrap();
            saved[field] = value;
            assert!(
                serde_json::from_value::<Predictor>(saved).is_err(),
                "{field}"
            );
        }
    }

    #[test]
    fn tournament_rejects_corrupt_table_values_and_indices() {
        let p = Predictor::with_kind(DirectionPredictorKind::Tournament, 4096, 8192, 13, 16);
        for (table, key, value) in [
            ("local_history", "2048", 1),
            ("local_history", "0", 2048),
            ("local", "2048", 1),
            ("global", "8192", 0),
            ("chooser", "0", 4),
        ] {
            let mut saved = serde_json::to_value(&p).unwrap();
            saved["direction"]["tournament"][table][key] = value.into();
            assert!(
                serde_json::from_value::<Predictor>(saved).is_err(),
                "{table}"
            );
        }
    }

    #[test]
    fn tournament_uses_global_history_for_correlated_branches() {
        let mut predictor = Predictor::with_kind(DirectionPredictorKind::Tournament, 8, 4, 1, 0);
        let mut errors = 0;
        for iteration in 0..40 {
            let prediction = predictor.lookup(0);
            let taken = iteration % 2 == 0;
            if iteration >= 8 {
                errors += usize::from(prediction.taken != taken);
            }
            predictor.train(0, taken, 16, true, prediction, ReturnStackAction::None);
        }
        assert_eq!(errors, 0);
    }

    #[test]
    fn pipeline_config_selects_direction_predictor() {
        let default = crate::cpu::PipelineConfig::default();
        assert_eq!(default.direction_predictor, DirectionPredictorKind::Gshare);
        let mut tournament = default;
        tournament.direction_predictor = DirectionPredictorKind::Tournament;
        let encoded = serde_json::to_string(&tournament).unwrap();
        let decoded: crate::cpu::PipelineConfig = serde_json::from_str(&encoded).unwrap();
        assert_eq!(
            decoded.direction_predictor,
            DirectionPredictorKind::Tournament
        );
        let legacy: crate::cpu::PipelineConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(legacy.direction_predictor, DirectionPredictorKind::Gshare);
    }

    #[test]
    fn speculative_history_updates_before_retirement_and_rolls_back() {
        let mut predictor = Predictor::new(8, 4, 2, 0);
        let before = predictor.history;
        let prediction = predictor.lookup(0);
        predictor.speculate_history(true);
        assert_ne!(predictor.history, before);
        assert_eq!(predictor.pending_history.len(), 1);
        predictor.rollback_history();
        assert_eq!(predictor.history, before);
        assert!(predictor.pending_history.is_empty());
        predictor.speculate_history(true);
        predictor.train(0, true, 16, true, prediction, ReturnStackAction::None);
        assert_eq!(
            predictor.history,
            ((before << 1) | 1) & predictor.history_mask
        );
        assert!(predictor.pending_history.is_empty());
    }

    #[test]
    fn direct_history_snapshot_restores_and_training_skips_history() {
        let mut predictor = Predictor::new(8, 4, 2, 4);
        let before = predictor.history_value();
        let snapshot = predictor.speculate_branch(true);
        assert_eq!(snapshot, before);
        assert_ne!(predictor.history_value(), before);
        predictor.restore_history(snapshot);
        assert_eq!(predictor.history_value(), before);
        let prediction = predictor.lookup(0);
        predictor.train_without_history(0, true, 16, true, prediction, ReturnStackAction::None);
        assert_eq!(predictor.history_value(), before);
        assert_eq!(
            predictor.advance_history(before, true),
            ((before << 1) | 1) & predictor.history_mask
        );
    }

    #[test]
    fn rollback_restores_the_oldest_pending_history() {
        let mut predictor = Predictor::new(8, 4, 2, 0);
        let before = predictor.history;
        predictor.speculate_history(true);
        predictor.speculate_history(false);
        predictor.rollback_history();
        assert_eq!(predictor.history, before);
        assert!(predictor.pending_history.is_empty());
    }

    #[test]
    fn pending_speculative_history_round_trips_in_checkpoint() {
        let mut predictor = Predictor::new(8, 4, 2, 2);
        predictor.speculate_history(true);
        let state = predictor.history;
        let encoded = serde_json::to_string(&predictor).unwrap();
        let mut restored: Predictor = serde_json::from_str(&encoded).unwrap();
        assert_eq!(restored.history, state);
        assert_eq!(restored.pending_history, predictor.pending_history);
        restored.rollback_history();
        assert_eq!(restored.history, 0);
    }
}
