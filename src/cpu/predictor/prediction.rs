use super::*;

fn predictor() -> Predictor {
    Predictor::ooo(DirectionPredictorKind::Tournament, 16, 8, 3, 2)
}

#[test]
fn btb_only_predictor_trains_direction_after_installing_the_target() {
    let mut p = Predictor::ooo(DirectionPredictorKind::Gshare, 64, 0, 0, 0);
    let branch = Decoded::new(0x00000463);
    for taken in [true, false, false] {
        let prediction = p.lookup_decoded(4, &branch);
        if prediction.taken != taken {
            p.squash_control(4, 12, taken, true, ReturnStackAction::None, false);
        } else {
            p.speculate_decoded(4, &branch, prediction);
        }
        p.retire_control(4, taken, 12, true, prediction, ReturnStackAction::None);
    }
    let prediction = p.lookup_decoded(4, &branch);
    assert!(prediction.hit && !prediction.taken);
}

#[test]
fn squash_installs_byte_indexed_tag_before_retirement() {
    let mut p = predictor();
    let prediction = p.lookup(4);
    p.squash_control(4, 80, true, false, ReturnStackAction::None, false);
    assert_eq!(p.lookup(4 + (16 << 16)).next, 80);
    assert!(!p.lookup(4 + (16 << 15)).hit);
    p.squash_control(20, 92, true, false, ReturnStackAction::None, false);
    p.retire_control(4, true, 80, false, prediction, ReturnStackAction::None);
    assert!(!p.lookup(4).hit);
    assert_eq!(p.lookup(20).next, 92);
}

#[test]
fn decoded_call_and_return_use_stack_even_when_btb_misses() {
    let mut p = predictor();
    let call = crate::riscv::Decoded::new(0x008000ef);
    let ret = crate::riscv::Decoded::new(0x00008067);
    let mark = p.history_mark();
    let prediction = p.lookup_decoded(4, &call);
    assert!(!prediction.taken);
    p.speculate_decoded(4, &call, prediction);
    let returned = p.lookup_decoded(12, &ret);
    assert!(returned.ras && returned.taken && !returned.hit);
    assert_eq!(returned.next, 8);
    p.rewind(mark);
    assert!(!p.lookup_decoded(12, &ret).taken);
}

#[test]
fn tournament_aliases_byte_addresses_in_ooo_only() {
    let mut p = predictor();
    p.squash_control(4, 80, true, true, ReturnStackAction::None, false);
    assert!(matches!(
        p.lookup(12).context,
        PredictionContext::Tournament { local: 1, .. }
    ));
    assert!(matches!(
        p.lookup(8).context,
        PredictionContext::Tournament { local: 0, .. }
    ));
}

#[test]
fn indirect_redirect_repairs_path_and_keeps_target_across_older_squash() {
    let mut p = predictor();
    let jump = Decoded::new(0x00010067);
    let mark = p.history_mark();
    p.speculate_decoded(4, &jump, p.lookup_decoded(4, &jump));
    p.rewind(mark);
    p.squash_control(4, 80, true, false, ReturnStackAction::None, true);
    assert!(!p.lookup(4).hit);
    assert!(!p.lookup_decoded(4, &jump).taken);
    p.squash_control(4, 128, true, false, ReturnStackAction::None, true);
    p.rewind(mark);
    assert_eq!(p.lookup_decoded(4, &jump).next, 80);
    p.speculate_decoded(4, &jump, p.lookup_decoded(4, &jump));
    assert_eq!(p.lookup_decoded(4, &jump).next, 128);
    p.rewind(mark);
    p.squash_control(8, 44, true, false, ReturnStackAction::None, false);
    assert!(!p.lookup_decoded(4, &jump).taken);
}

#[test]
fn checkpoint_restores_indirect_context_and_replacement_and_reset_discards_it() {
    let mut p = predictor();
    let jump = Decoded::new(0x00010067);
    let first = p.lookup_decoded(4, &jump);
    p.squash_control(4, 80, true, false, ReturnStackAction::None, true);
    p.retire_control(4, true, 80, false, first, ReturnStackAction::None);
    let mark = p.history_mark();
    p.squash_control(4, 128, true, false, ReturnStackAction::None, true);
    p.rewind(mark);
    let state = serde_json::to_value(&p).unwrap();
    let mut restored: Predictor = serde_json::from_value(state).unwrap();
    assert_eq!(restored.lookup_decoded(4, &jump).next, 128);
    for pc in [260, 516, 772] {
        for predictor in [&mut p, &mut restored] {
            let before = predictor.history_mark();
            predictor.squash_control(pc, 32, true, false, ReturnStackAction::None, true);
            predictor.rewind(before);
        }
        assert_eq!(
            serde_json::to_value(&restored).unwrap(),
            serde_json::to_value(&p).unwrap()
        );
    }
    restored.reset();
    assert!(!restored.lookup_decoded(4, &jump).taken);
    assert_eq!(
        serde_json::to_value(&restored).unwrap(),
        serde_json::to_value(predictor()).unwrap()
    );
}
