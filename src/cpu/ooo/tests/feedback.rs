use super::*;

#[test]
fn backpressure_crosses_rename_and_decode_on_separate_edges() {
    let two = NonZeroUsize::new(2).unwrap();
    let config = OutOfOrderConfig {
        fetch_width: two,
        decode_width: two,
        fetch_depth: NonZeroUsize::new(16).unwrap(),
        rename_to_decode_delay: 2,
        decode_to_fetch_delay: 2,
        ..OutOfOrderConfig::minimal()
    };
    let mut cpu = one_block(config, 3, &[0x13; 16]);
    cpu.pause_fetch(false);
    for (edge, (fetched, decoded)) in [(2, 2), (4, 4), (6, 4), (8, 4), (8, 4), (8, 6)]
        .into_iter()
        .enumerate()
    {
        cpu.on_event((edge as u64 + 1) * 3, SourceEvent::Wake);
        assert_eq!(
            (cpu.metrics.fetched, cpu.metrics.decoded),
            (fetched, decoded),
            "edge {}",
            edge + 1
        );
    }
}

fn pair(extra: serde_json::Value, words: &[u32]) -> OutOfOrderCore {
    let mut cfg = serde_json::to_value(OutOfOrderConfig::minimal()).unwrap();
    cfg["fetch_width"] = words.len().into();
    cfg["fetch_depth"] = 4.into();
    cfg.as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    one_block(serde_json::from_value(cfg).unwrap(), 3, words)
}

#[test]
fn rob_reservations_stall_rename_before_arrival_and_until_feedback() {
    for delay in [1, 3] {
        let mut cpu = pair(
            serde_json::json!({"rob_entries":1,"rename_to_rob_delay":4,"commit_to_rename_delay":delay}),
            &[0x13; 2],
        );
        for edge in 1..=5 + delay {
            cpu.on_event(edge * 3, SourceEvent::Wake);
            assert_eq!(cpu.metrics.dispatched, 1 + u64::from(edge == 5 + delay));
            assert_eq!(cpu.metrics.committed, u64::from(edge >= 5));
        }
    }
}

#[test]
fn iq_returns_after_iew_feedback_delay() {
    let mut cpu = pair(
        serde_json::json!({"issue_queue_entries":1,"iew_to_rename_delay":3}),
        &[0x13; 2],
    );
    for edge in 1..=4 {
        cpu.on_event(edge * 3, SourceEvent::Wake);
        assert_eq!(cpu.metrics.dispatched, 1 + u64::from(edge == 4));
    }
}

#[test]
fn previous_mapping_returns_after_rename_consumes_commit() {
    for delay in [0, 1, 3] {
        let mut cpu = pair(
            serde_json::json!({"physical_registers":33,"commit_to_rename_delay":delay}),
            &[0x00100093, 0x00208093],
        );
        for edge in 1..=4 + delay {
            cpu.on_event(edge * 3, SourceEvent::Wake);
            assert_eq!(cpu.metrics.dispatched, 1 + u64::from(edge >= 3 + delay));
        }
        assert_eq!(cpu.arch.registers[1], 3);
    }
}

#[test]
fn load_release_crosses_commit_and_iew_before_rename() {
    let mut cpu = pair(
        serde_json::json!({"load_queue_entries":1,"commit_to_iew_delay":2,"iew_to_rename_delay":3}),
        &[0x00013083, 0x00813183],
    );
    let actions = cpu.on_event(3, SourceEvent::Wake);
    let id = actions
        .iter()
        .find_map(|a| match a {
            SourceAction::Send {
                id,
                operation: Operation::Read { .. },
                ..
            } => Some(*id),
            _ => None,
        })
        .unwrap();
    cpu.on_event(
        4,
        SourceEvent::Response(Response {
            source: 0,
            id,
            result: ResponseResult::ReadData(vec![0; 8].into()),
        }),
    );
    for edge in 2..=7 {
        cpu.on_event(edge * 3, SourceEvent::Wake);
        assert_eq!(cpu.metrics.dispatched, 1 + u64::from(edge == 7));
    }
}

#[test]
fn pending_returns_keep_a_paused_window_out_of_checkpoint() {
    let mut cpu = pair(
        serde_json::json!({"commit_to_rename_delay":3}),
        &[0x00100093],
    );
    for edge in 1..=5 {
        cpu.on_event(edge * 3, SourceEvent::Wake);
        assert_eq!(cpu.checkpoint_ready(), edge == 5);
    }
    assert_eq!(
        cpu.rename.available(),
        cpu.config.physical_registers.get() - 32
    );
}

#[test]
fn store_credit_waits_for_ack_and_iew_feedback() {
    let mut cpu = pair(
        serde_json::json!({"store_queue_entries":1,"iew_to_rename_delay":3,"commit_to_iew_delay":1}),
        &[0x00213023, 0x00213423],
    );
    let mut sent = None;
    for edge in 1..=5 {
        for a in cpu.on_event(edge * 3, SourceEvent::Wake) {
            if let SourceAction::Send {
                id,
                operation: Operation::Write { .. },
                ..
            } = a
            {
                assert_eq!(edge, 3);
                sent = Some(id);
            }
        }
    }
    cpu.on_event(
        16,
        SourceEvent::Response(Response {
            source: 0,
            id: sent.unwrap(),
            result: ResponseResult::WriteAck,
        }),
    );
    for edge in 6..=9 {
        cpu.on_event(edge * 3, SourceEvent::Wake);
        assert_eq!(cpu.metrics.dispatched, 1 + u64::from(edge == 9));
    }
}

#[test]
fn squash_waits_for_the_last_batch_before_recycling_destinations() {
    let mut cpu = pair(
        serde_json::json!({"decode_width":2,"rename_width":2,"squash_width":1,"rename_to_iew_delay":4,"commit_to_rename_delay":2,"rename_to_rob_delay":1}),
        &[0x00100093, 0x00208093],
    );
    cpu.on_event(3, SourceEvent::Wake);
    let free = cpu.rename.available();
    assert_eq!(cpu.rob.resident(3), 0);
    assert_eq!(cpu.rename_rob(), 2);
    cpu.redirect(0, Redirect::Replay, 3);
    for edge in 2..=5 {
        cpu.on_event(edge * 3, SourceEvent::Wake);
        assert_eq!(cpu.rename.available(), free + if edge == 5 { 2 } else { 0 });
        assert_eq!(cpu.metrics.committed, 0);
        assert_eq!(cpu.rob.resident(edge * 3), 0);
    }
    assert_eq!(cpu.rename.mapping(1), 1);
    assert!(cpu.checkpoint_ready());
}
