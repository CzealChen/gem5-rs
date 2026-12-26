use super::*;

#[test]
fn commit_squashes_decode_independently_of_fetch() {
    for (decode, fetch) in [(0, 3), (1, 3), (3, 1), (3, 0)] {
        let four = NonZeroUsize::new(4).unwrap();
        let config = OutOfOrderConfig {
            fetch_width: four,
            fetch_depth: four,
            decode_width: four,
            rename_width: NonZeroUsize::MIN,
            commit_to_decode_delay: decode,
            commit_to_fetch_delay: fetch,
            ..OutOfOrderConfig::minimal()
        };
        let mut cpu = timing::one_block(config, 3, &[0x02000063, 0x13, 0x13, 0x13]);
        for edge in 1..=5 {
            cpu.on_event(edge * 3, SourceEvent::Wake);
            assert_eq!(cpu.decode_queue.is_empty(), edge > decode as u64);
            assert_eq!(cpu.fetch_pc == 32, edge > fetch as u64);
            assert_eq!(cpu.metrics.dispatched, 1);
        }
    }
}

#[test]
fn commit_accepts_the_iew_squash_only_after_transport() {
    let two = NonZeroUsize::new(2).unwrap();
    let config = OutOfOrderConfig {
        fetch_width: two,
        decode_width: two,
        rename_width: two,
        iew_to_commit_delay: 3,
        ..OutOfOrderConfig::minimal()
    };
    let (cpu, _) = drive_with_config(
        &[0x00000863, 0x00900293, 0, 0, 0x00300313, 0],
        config,
        |cpu| match cpu.last_event.unwrap() {
            1..=3 => {
                assert_eq!(cpu.metrics.branch_redirects, 1);
                assert_eq!(cpu.metrics.invalidated, 0);
                assert_eq!(cpu.metrics.committed, 0);
            }
            4 => {
                assert!(cpu.metrics.invalidated >= 1);
                assert_eq!(cpu.metrics.committed, 0);
            }
            _ => {}
        },
    );
    assert_eq!(cpu.arch.registers[5..7], [0, 3]);
}

#[test]
fn feedback_reaches_each_stage_on_its_own_edge() {
    let four = NonZeroUsize::new(4).unwrap();
    let config = OutOfOrderConfig {
        fetch_width: four,
        fetch_depth: four,
        decode_width: four,
        rename_width: four,
        dispatch_width: four,
        issue_width: NonZeroUsize::MIN,
        iew_to_commit_delay: 1,
        commit_to_rename_delay: 2,
        commit_to_iew_delay: 3,
        commit_to_fetch_delay: 4,
        iew_to_fetch_delay: 9,
        ..OutOfOrderConfig::minimal()
    };
    let mut cpu = timing::one_block(config, 3, &[0x02000063, 0x00100193, 0x00218213, 0x00320293]);
    for edge in 1..=7 {
        if edge == 7 {
            cpu.pause_fetch(false);
        }
        let actions = cpu.on_event(edge * 3, SourceEvent::Wake);
        assert_eq!(cpu.rename.mapping(5) == 5, edge >= 4);
        assert_eq!(cpu.iq.is_empty(), edge >= 5);
        if edge <= 6 {
            assert_eq!(cpu.fetch_pc, if edge < 6 { 16 } else { 32 });
            assert!(!cpu.checkpoint_ready());
        } else {
            assert!(matches!(actions[0], SourceAction::Send { address, .. } if address.0 == 32));
        }
    }
    assert_eq!(cpu.arch.registers[3..6], [0; 3]);
}

#[test]
fn rob_squashing_blocks_rename_and_dispatch_but_fetch_can_restart() {
    let four = NonZeroUsize::new(4).unwrap();
    let config = OutOfOrderConfig {
        fetch_width: four,
        fetch_depth: four,
        decode_width: four,
        rename_width: four,
        dispatch_width: four,
        squash_width: Some(NonZeroUsize::MIN),
        commit_to_rename_delay: 2,
        commit_to_iew_delay: 4,
        commit_to_fetch_delay: 1,
        ..OutOfOrderConfig::minimal()
    };
    let (cpu, requests) = drive_with_config(
        &[
            0x02000063, 0x13, 0x13, 0x13, 0, 0, 0, 0, 0x00700193, 0, 0, 0,
        ],
        config,
        |cpu| {
            let edge = cpu.last_event.unwrap();
            if (4..=5).contains(&edge) {
                assert_eq!(cpu.metrics.dispatched, 4);
            }
            if (4..=7).contains(&edge) {
                assert_eq!(cpu.metrics.iew_dispatched, 4);
            }
        },
    );
    assert!(requests.iter().any(|(at, pc, _)| (*at, *pc) == (3, 32)));
    assert_eq!(cpu.arch.registers[3], 7);
}

#[test]
fn dispatch_reservations_last_until_iew_sees_the_squash() {
    let four = NonZeroUsize::new(4).unwrap();
    let config = OutOfOrderConfig {
        fetch_width: four,
        fetch_depth: four,
        decode_width: four,
        rename_width: four,
        dispatch_width: NonZeroUsize::MIN,
        commit_to_iew_delay: 3,
        ..OutOfOrderConfig::minimal()
    };
    let mut cpu = timing::one_block(config, 1, &[0x02000063, 0x00013083, 0x00213023, 0x00100193]);
    for edge in 1..=4 {
        cpu.on_event(edge, SourceEvent::Wake);
        assert_eq!(cpu.iq_used(), if edge < 4 { 3 } else { 0 });
        assert_eq!(cpu.load_queue_used(), usize::from(edge < 4));
        assert_eq!(cpu.store_queue_used(), usize::from(edge < 4));
        assert_eq!(cpu.checkpoint_ready(), edge == 4);
    }
    assert_eq!(cpu.metrics.loads_sent, 0);
    assert_eq!(cpu.metrics.store_writes_sent, 0);
}

#[test]
fn older_branch_supersedes_inflight_redirect_and_stale_load() {
    let four = NonZeroUsize::new(4).unwrap();
    for delay in [1, 7] {
        let config = OutOfOrderConfig {
            fetch_width: four,
            fetch_depth: four,
            decode_width: four,
            rename_width: four,
            dispatch_width: four,
            issue_width: four,
            multiply_latency: four,
            issue_to_execute_delay: 1,
            iew_to_commit_delay: 2,
            commit_to_rename_delay: 1,
            commit_to_iew_delay: 1,
            commit_to_fetch_delay: delay,
            history_bits: 4,
            ..OutOfOrderConfig::minimal()
        };
        let mut words = [0x13; 16];
        words[..4].copy_from_slice(&[0x020000b3, 0x02008663, 0x00000c63, 0x00013283]);
        words[8] = 0x00900313;
        words[12] = 0x00700393;
        words[13] = 0;
        let (cpu, _) = drive_with_config(&words, config, |cpu| {
            let edge = cpu.last_event.unwrap();
            if edge == 4 + delay as u64 {
                assert_eq!(cpu.fetch_pc, 32);
            }
            if edge == 8 + delay as u64 {
                assert_eq!(cpu.fetch_pc, 48);
            }
        });
        assert_eq!(cpu.metrics.branch_redirects, 2);
        assert_eq!(cpu.metrics.loads_cancelled, 1);
        assert_eq!(cpu.arch.registers[5..8], [0, 0, 7]);
        assert_eq!(
            cpu.arch.commits.iter().map(|c| c.pc).collect::<Vec<_>>(),
            [0, 4, 48]
        );
    }
}

#[test]
fn replay_arbitrates_by_age_and_includes_its_own_load() {
    let four = NonZeroUsize::new(4).unwrap();
    let config = OutOfOrderConfig {
        fetch_width: four,
        fetch_depth: four,
        decode_width: four,
        rename_width: four,
        dispatch_width: four,
        issue_width: four,
        iew_to_commit_delay: 2,
        commit_to_fetch_delay: 2,
        ..OutOfOrderConfig::minimal()
    };
    for (words, victim, target, surviving) in [
        ([0x00013283, 0x02000063, 0x13, 0x13], 0, 0, 0),
        ([0x02000063, 0x00013283, 0x13, 0x13], 1, 32, 1),
    ] {
        let mut cpu = timing::one_block(config, 1, &words);
        let actions = wake_and_accept(&mut cpu, 1);
        let SourceAction::Send {
            id,
            operation: Operation::Read { .. },
            ..
        } = actions[0]
        else {
            panic!()
        };
        assert_eq!(cpu.metrics.loads_sent, 1);
        assert_eq!(cpu.metrics.branch_redirects, 1);
        cpu.redirect(victim, Redirect::Replay, 1);
        for edge in 2..=5 {
            cpu.on_event(edge, SourceEvent::Wake);
            assert_eq!(
                cpu.metrics.invalidated,
                if edge < 3 { 0 } else { 4 - surviving }
            );
            assert_eq!(cpu.metrics.loads_cancelled, u64::from(edge >= 3));
            assert_eq!(cpu.fetch_pc, if edge < 5 { 16 } else { target });
        }
        assert_eq!(cpu.metrics.committed, surviving);
        cpu.on_event(6, SourceEvent::Wake);
        assert!(!cpu.checkpoint_ready());
        cpu.on_event(
            7,
            SourceEvent::Response(Response {
                id,
                source: 0,
                result: ResponseResult::ReadData(41u64.to_le_bytes().to_vec().into()),
            }),
        );
        assert!(cpu.checkpoint_ready());
        assert_eq!(cpu.arch.registers[5], 0);
    }
}

fn sv39_machine() -> crate::machine::Machine {
    use crate::machine::{CounterValues, Machine};
    let mut machine = Machine::with_sv39(Default::default());
    let counters = CounterValues::default();
    for (csr, value) in [
        (0x3b0, u64::MAX),
        (0x3a0, 0x1f),
        (0x180, (8 << 60) | 1),
        (0x300, (1 << 17) | (1 << 11)),
    ] {
        let mut registers = [0; 32];
        registers[1] = value;
        let change = machine
            .prepare(0, csr << 20 | 0x9073, &registers, counters)
            .unwrap()
            .unwrap();
        machine.apply(change.effect, counters);
    }
    machine
}

#[test]
fn redirected_fetch_withdraws_a_rejected_page_walk_before_reusing_the_walker() {
    use crate::memory::{CpuSource, TargetSend};
    let mut cpu = timing::one_block(
        OutOfOrderConfig {
            iew_to_commit_delay: 2,
            fetch_depth: NonZeroUsize::new(4).unwrap(),
            ..OutOfOrderConfig::minimal()
        },
        1,
        &[0x00000463],
    );
    let mut machine = sv39_machine();
    let counters = crate::machine::CounterValues::default();
    let mret = machine
        .prepare(0, 0x30200073, &[0; 32], counters)
        .unwrap()
        .unwrap();
    machine.apply(mret.effect, counters);
    cpu.arch.machine = Some(machine);
    cpu.pause_fetch(false);
    cpu.on_event(1, SourceEvent::Wake);
    let request = cpu
        .on_event(2, SourceEvent::Wake)
        .iter()
        .find_map(submitted)
        .unwrap();
    assert_eq!(request.operation, Operation::PageTableRead);
    cpu.on_admission(Tick(2), &request, TargetSend::Rejected);
    let redirect = cpu.on_event(3, SourceEvent::Wake);
    assert!(
        redirect.contains(&SourceAction::WithdrawIfPending { id: request.id }),
        "{redirect:?}"
    );
    cpu.on_withdraw(Tick(3), request.id);
    assert_eq!(cpu.cpu_counters(3).unwrap()["ptw_stale"], 1);
    cpu.on_event(4, SourceEvent::Wake);
    let next = cpu
        .on_event(5, SourceEvent::Wake)
        .iter()
        .find_map(submitted)
        .unwrap();
    assert_ne!(next.id, request.id);
    assert_eq!(next.operation, Operation::PageTableRead);
}

fn data_walk() -> (OutOfOrderCore, u64) {
    let mut cpu = timing::one_block(OutOfOrderConfig::minimal(), 1, &[0x00013083]);
    cpu.arch.machine = Some(sv39_machine());
    let actions = cpu.on_event(1, SourceEvent::Wake);
    let SourceAction::Send {
        id,
        operation: Operation::PageTableRead,
        ..
    } = actions[0]
    else {
        panic!()
    };
    (cpu, id)
}

#[test]
fn live_data_walk_resumes_the_load_only_after_the_leaf_response() {
    let (mut cpu, root) = data_walk();
    assert_eq!(cpu.metrics.memory_unit_cycles, 1);
    let response = |id, value: u64| {
        SourceEvent::Response(Response {
            source: 0,
            id,
            result: ResponseResult::ReadData(value.to_le_bytes().to_vec().into()),
        })
    };
    let actions = cpu.on_event(2, response(root, 0x801));
    let SourceAction::Send {
        id: leaf,
        operation: Operation::PageTableRead,
        ..
    } = actions[0]
    else {
        panic!()
    };
    assert!(
        !cpu.on_event(2, SourceEvent::Wake)
            .iter()
            .any(|action| matches!(action, SourceAction::Send { .. }))
    );
    cpu.on_event(3, response(leaf, 0x43));
    let actions = wake_and_accept(&mut cpu, 3);
    assert_eq!(cpu.metrics.memory_unit_cycles, 2);
    let SourceAction::Send {
        id,
        operation: Operation::Read { size: 8 },
        address,
        ..
    } = actions[0]
    else {
        panic!()
    };
    assert_eq!(address.0, 256);
    cpu.on_event(4, response(id, 42));
    for edge in 4..=8 {
        cpu.on_event(edge, SourceEvent::Wake);
    }
    assert_eq!(cpu.arch.registers[1], 42);
    assert_eq!(cpu.metrics.loads_sent, 1);
    assert!(cpu.checkpoint_ready());
}

#[test]
fn squashed_data_walk_releases_its_walker_once_without_resuming() {
    use crate::memory::CpuSource;
    for accepted in [false, true] {
        let (mut cpu, id) = data_walk();
        cpu.redirect(0, Redirect::Replay, 1);
        let actions = cpu.on_event(2, SourceEvent::Wake);
        assert!(actions.contains(&SourceAction::WithdrawIfPending { id }));
        assert!(!cpu.checkpoint_ready());
        if accepted {
            let actions = cpu.on_event(
                3,
                SourceEvent::Response(Response {
                    source: 0,
                    id,
                    result: ResponseResult::ReadData(0x801u64.to_le_bytes().to_vec().into()),
                }),
            );
            assert!(
                !actions
                    .iter()
                    .any(|action| matches!(action, SourceAction::Send { .. }))
            );
        } else {
            cpu.on_withdraw(Tick(2), id);
        }
        let counts = cpu.cpu_counters(3).unwrap();
        assert_eq!(counts["ptw_stale"], 1);
        assert_eq!(counts["ptw_ticks"], if accepted { 2 } else { 1 });
        assert_eq!(cpu.metrics.loads_cancelled, 0);
        for edge in 4..=8 {
            cpu.on_event(edge, SourceEvent::Wake);
        }
        assert!(cpu.checkpoint_ready());
    }
}

#[test]
fn outside_replay_cannot_withdraw_a_request_delivered_before_the_next_wake() {
    for fetch in [true, false] {
        let mut cpu = timing::one_block(
            OutOfOrderConfig {
                fetch_depth: NonZeroUsize::new(8).unwrap(),
                ..OutOfOrderConfig::minimal()
            },
            1,
            &[0x00013083],
        );
        cpu.pause_fetch(!fetch);
        let actions = cpu.on_event(1, SourceEvent::Wake);
        let id = actions
            .iter()
            .find_map(|a| match a {
                SourceAction::Send { id, operation, .. }
                    if matches!(operation, Operation::Fetch { .. }) == fetch =>
                {
                    Some(*id)
                }
                _ => None,
            })
            .unwrap();
        cpu.redirect(0, Redirect::Replay, 1);
        let actions = cpu.on_event(
            2,
            SourceEvent::Response(Response {
                source: 0,
                id,
                result: ResponseResult::Fault(TargetFault::Unmapped),
            }),
        );
        assert!(!actions.contains(&SourceAction::WithdrawIfPending { id }));
        assert_eq!(cpu.metrics.loads_completed, 0);
        assert!(cpu.arch.fault.is_none());
    }
}

#[test]
fn waiting_trap_has_priority_over_younger_iew_requests() {
    for transport in [0, 1] {
        let config = OutOfOrderConfig {
            fetch_width: NonZeroUsize::new(4).unwrap(),
            fetch_depth: NonZeroUsize::new(4).unwrap(),
            trap_latency: 5,
            iew_to_commit_delay: transport,
            ..OutOfOrderConfig::minimal()
        };
        let mut cpu = timing::one_block(config, 1, &[0x00113283, 0x13, 0x13, 0x02000063]);
        cpu.arch.machine = Some(crate::machine::Machine::default());
        for edge in 1..=4 {
            cpu.on_event(edge, SourceEvent::Wake);
        }
        assert!(cpu.trap_ready_at.is_some());
        assert_eq!(cpu.metrics.branch_redirects, 1);
        assert_eq!(cpu.fetch_pc, 16);
        for edge in 5..=9 {
            cpu.on_event(edge, SourceEvent::Wake);
        }
        assert_eq!(cpu.arch.machine.as_ref().unwrap().snapshot().mcause, 4);
        assert_eq!(cpu.metrics.committed, 0);
        assert_eq!(cpu.fetch_pc, 0);
        assert!(cpu.checkpoint_ready());
    }
}
