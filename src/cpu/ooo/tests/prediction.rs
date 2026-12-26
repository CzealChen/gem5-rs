use super::*;

#[test]
fn prediction_token_restores_exact_pre_branch_history() {
    let mut model = Predictor::ooo(DirectionPredictorKind::Gshare, 16, 16, 4, 4);
    let predictor: &mut dyn BranchPredictor = &mut model;
    let branch = Decoded::new(0x00000463);
    let (prediction, mark) = predictor.predict_and_speculate(0, &branch);
    predictor.predict_and_speculate(4, &branch);
    predictor.redirect_control(mark, 0, 8, true, &branch);
    let training = TrainingData {
        prediction,
        taken: true,
        conditional: true,
        return_action: ReturnStackAction::None,
    };
    assert_eq!(predictor.retire_branch(0, 8, training, 0), 1);
    assert!(model.speculation_empty());
    assert_eq!(model.history_value(), 1);
}

#[test]
fn indirect_redirect_survives_cpu_restore_and_rejects_invalid_history() {
    let config = OutOfOrderConfig::minimal();
    let mut cpu = timing::one_block(config, 1, &[0x00010067]);
    for edge in 1..=8 {
        cpu.on_event(edge, SourceEvent::Wake);
    }
    assert_eq!(cpu.arch.pc, 256);
    assert!(!cpu.predictor.lookup(0).hit);
    let saved = cpu.save_cpu().unwrap();
    assert_eq!(
        saved["predictor"]["indirect"]["path"],
        serde_json::json!([256])
    );
    cpu.restore_cpu(saved.clone()).unwrap();
    assert_eq!(cpu.save_cpu().unwrap(), saved);
    let mut invalid = saved.clone();
    invalid["predictor"]["indirect"]["history"] = 8192.into();
    assert!(cpu.restore_cpu(invalid).is_err());
    assert_eq!(cpu.save_cpu().unwrap(), saved);
}
