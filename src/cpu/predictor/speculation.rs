use super::{Prediction, Predictor, ReturnStackAction, pops_stack};

#[derive(Clone, Copy, Default)]
pub(in crate::cpu) struct HistoryMark {
    position: u64,
}

#[derive(Clone, Copy)]
struct Control {
    pc: u64,
    taken: bool,
    conditional: bool,
    action: ReturnStackAction,
    indirect_target: Option<u64>,
}

pub(super) struct Speculation {
    control: Control,
    global: u64,
    indirect_history: u16,
    undo: Undo,
}

pub(super) struct LocalHistory {
    pub slot: usize,
    pub previous: Option<usize>,
}

#[derive(Default)]
pub(super) struct Undo {
    local: Option<LocalHistory>,
    popped: Option<u64>,
    evicted: Option<u64>,
    pushed: bool,
}

impl Predictor {
    pub(in crate::cpu) fn history_mark(&self) -> HistoryMark {
        HistoryMark {
            position: self
                .retired_branches
                .wrapping_add(self.speculation.len() as u64),
        }
    }

    pub(in crate::cpu) fn speculation_empty(&self) -> bool {
        self.speculation.is_empty()
    }

    pub(super) fn update_stack(&mut self, pc: u64, action: ReturnStackAction) -> Undo {
        let mut undo = Undo::default();
        if pops_stack(action) {
            undo.popped = self.return_stack.pop_back();
        }
        if self.return_stack_entries != 0
            && matches!(action, ReturnStackAction::Push | ReturnStackAction::PopPush)
        {
            if self.return_stack.len() == self.return_stack_entries {
                undo.evicted = self.return_stack.pop_front();
            }
            self.return_stack.push_back(pc.wrapping_add(4));
            undo.pushed = true;
        }
        undo
    }

    pub(in crate::cpu) fn speculate_decoded(
        &mut self,
        pc: u64,
        inst: &super::Decoded,
        prediction: Prediction,
    ) {
        let action = inst.return_stack_action();
        self.advance_control(Control {
            pc,
            taken: prediction.taken,
            conditional: inst.class == super::Class::Branch,
            action,
            indirect_target: indirect_target(
                inst.class == super::Class::Jalr,
                action,
                prediction.next,
            ),
        });
    }

    pub(in crate::cpu) fn squash_control(
        &mut self,
        pc: u64,
        target: u64,
        taken: bool,
        conditional: bool,
        action: ReturnStackAction,
        indirect: bool,
    ) {
        if taken && !indirect {
            self.update_btb(pc, true, target, conditional, action);
        }
        let indirect_target = indirect_target(indirect, action, target);
        if taken && indirect_target.is_some() {
            self.indirect
                .as_mut()
                .expect("OOO indirect predictor")
                .record(pc, target);
        }
        self.advance_control(Control {
            pc,
            taken,
            conditional,
            action,
            indirect_target,
        });
    }

    #[cfg(test)]
    pub(in crate::cpu) fn speculate_control(
        &mut self,
        pc: u64,
        taken: bool,
        conditional: bool,
        action: ReturnStackAction,
    ) {
        self.advance_control(Control {
            pc,
            taken,
            conditional,
            action,
            indirect_target: None,
        });
    }

    fn advance_control(&mut self, control: Control) {
        let Control {
            pc,
            taken,
            conditional,
            action,
            indirect_target,
        } = control;
        let indirect_history = self
            .indirect
            .as_mut()
            .map_or(0, |p| p.advance(taken, indirect_target));
        let mut undo = self.update_stack(pc, action);
        if conditional {
            undo.local = self.direction.advance_local(self.index_pc(pc), taken);
        }
        self.speculation.push_back(Speculation {
            control,
            indirect_history,
            global: self.history,
            undo,
        });
        self.update_history(taken);
    }

    fn index(&self, mark: HistoryMark) -> usize {
        let keep = mark.position.wrapping_sub(self.retired_branches) as usize;
        assert!(keep <= self.speculation.len());
        keep
    }

    pub(in crate::cpu) fn history_at(&self, mark: HistoryMark) -> u64 {
        self.speculation
            .get(self.index(mark))
            .map_or(self.history, |entry| entry.global)
    }

    pub(in crate::cpu) fn correct_direction(&mut self, mark: HistoryMark, taken: bool) {
        let index = self.index(mark);
        self.speculation[index].control.taken = taken;
        let controls: Vec<_> = self
            .speculation
            .range(index..)
            .map(|entry| entry.control)
            .collect();
        self.rewind(mark);
        for control in controls {
            self.advance_control(control);
        }
    }

    pub(in crate::cpu) fn rewind(&mut self, mark: HistoryMark) {
        let keep = self.index(mark);
        self.restore_history(self.history_at(mark));
        while self.speculation.len() > keep {
            let entry = self.speculation.pop_back().unwrap();
            if let Some(indirect) = &mut self.indirect {
                indirect.rewind(
                    entry.indirect_history,
                    entry.control.indirect_target.is_some(),
                );
            }
            let undo = entry.undo;
            if let Some(local) = undo.local {
                self.direction.restore_local(local);
            }
            if undo.pushed {
                self.return_stack.pop_back().expect("speculative push");
            }
            if let Some(old) = undo.evicted {
                self.return_stack.push_front(old);
            }
            if let Some(old) = undo.popped {
                self.return_stack.push_back(old);
            }
        }
    }

    pub(in crate::cpu) fn rewind_all(&mut self, global: u64) {
        self.rewind(HistoryMark {
            position: self.retired_branches,
        });
        debug_assert_eq!(self.history, global);
    }

    pub(in crate::cpu) fn retire_control(
        &mut self,
        pc: u64,
        taken: bool,
        target: u64,
        conditional: bool,
        prediction: Prediction,
        action: ReturnStackAction,
    ) {
        self.speculation
            .pop_front()
            .expect("retiring control prediction");
        self.retired_branches = self.retired_branches.wrapping_add(1);
        if conditional {
            self.direction.train(pc, taken, prediction.context);
        }
        if let Some(indirect) = &mut self.indirect {
            indirect.commit();
            if conditional
                && prediction.hit
                && matches!(prediction.context, super::PredictionContext::None)
                && let Some((index, tag)) = self.btb_key(pc)
                && let Some(entry) = self
                    .entries
                    .get_mut(&index)
                    .filter(|entry| entry.pc == tag && entry.conditional)
            {
                entry.counter = super::trained_counter(entry.counter, taken);
            }
        } else {
            self.update_btb(pc, taken, target, conditional, action);
        }
    }
}

fn indirect_target(indirect: bool, action: ReturnStackAction, target: u64) -> Option<u64> {
    (indirect && !pops_stack(action)).then_some(target)
}
