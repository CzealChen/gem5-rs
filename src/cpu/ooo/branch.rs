use super::*;

pub(super) trait BranchPredictor {
    fn predict_and_speculate(
        &mut self,
        pc: u64,
        instruction: &Decoded,
    ) -> (Prediction, HistoryMark);
    fn redirect_control(
        &mut self,
        mark: HistoryMark,
        pc: u64,
        target: u64,
        taken: bool,
        instruction: &Decoded,
    );
    fn retire_branch(
        &mut self,
        pc: u64,
        target: u64,
        training: TrainingData,
        committed_history: u64,
    ) -> u64;
}

impl BranchPredictor for Predictor {
    fn predict_and_speculate(
        &mut self,
        pc: u64,
        instruction: &Decoded,
    ) -> (Prediction, HistoryMark) {
        let mark = self.history_mark();
        let prediction = self.lookup_decoded(pc, instruction);
        if instruction.class.control() {
            self.speculate_decoded(pc, instruction, prediction);
        }
        (prediction, mark)
    }

    fn redirect_control(
        &mut self,
        mark: HistoryMark,
        pc: u64,
        target: u64,
        taken: bool,
        instruction: &Decoded,
    ) {
        self.rewind(mark);
        self.squash_control(
            pc,
            target,
            taken,
            instruction.class == Class::Branch,
            instruction.return_stack_action(),
            instruction.class == Class::Jalr,
        );
    }

    fn retire_branch(
        &mut self,
        pc: u64,
        target: u64,
        training: TrainingData,
        committed_history: u64,
    ) -> u64 {
        self.retire_control(
            pc,
            training.taken,
            target,
            training.conditional,
            training.prediction,
            training.return_action,
        );
        self.advance_history(committed_history, training.taken)
    }
}
