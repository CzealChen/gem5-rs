use super::*;

#[path = "feedback.rs"]
mod feedback;

#[test]
fn single_cycle_result_precedes_a_simultaneous_fu_completion() {
    let config = OutOfOrderConfig {
        issue_to_execute_delay: 1,
        issue_width: NonZeroUsize::MIN,
        wb_width: NonZeroUsize::MIN,
        multiply_latency: NonZeroUsize::new(3).unwrap(),
        ..wide_config(4, 4)
    };
    let mut cpu = one_block(config, 3, &[0x022100b3, 0x00100193, 0x00200213, 0x00120293]);
    for edge in 1..=4 {
        cpu.on_event(edge * 3, SourceEvent::Wake);
        assert_eq!(cpu.metrics.issued, edge);
    }
    assert_eq!(cpu.metrics.writebacks, 2);
    assert_eq!(cpu.metrics.committed, 0);
    for edge in 5..=8 {
        cpu.on_event(edge * 3, SourceEvent::Wake);
    }
    assert_eq!(cpu.arch.registers[1], 65536);
    assert_eq!(cpu.arch.registers[5], 3);
    assert_eq!(cpu.metrics.committed, 4);
    assert!(cpu.checkpoint_ready());
}

#[test]
fn tied_fu_events_forward_the_last_scheduled_result_first() {
    for delay in [1, 3] {
        let config = OutOfOrderConfig {
            issue_to_execute_delay: delay,
            issue_width: NonZeroUsize::new(4).unwrap(),
            wb_width: NonZeroUsize::MIN,
            multiply_divide_units: NonZeroUsize::new(2).unwrap(),
            multiply_latency: NonZeroUsize::new(3).unwrap(),
            ..wide_config(4, 4)
        };
        let mut cpu = one_block(config, 1, &[0x022100b3, 0x022101b3, 0x00118213, 0x00300293]);
        let first = delay as u64 + 3;
        for edge in 1..=first {
            cpu.on_event(edge, SourceEvent::Wake);
            assert_eq!(cpu.metrics.issued, 3 + u64::from(edge == first));
        }
        assert_eq!(cpu.metrics.committed, 0);
        assert_eq!(cpu.metrics.writeback_stalled_cycles, 1);
        for edge in first + 1..=first + 6 {
            cpu.on_event(edge, SourceEvent::Wake);
        }
        assert_eq!(cpu.arch.registers[4], 65537);
        assert_eq!(cpu.metrics.committed, 4);
        assert!(cpu.checkpoint_ready());
    }
}

#[test]
fn execution_edge_wakes_dependents_and_shares_writeback_bandwidth() {
    for delay in [1, 3] {
        for latency in [1, 3] {
            let config = OutOfOrderConfig {
                issue_to_execute_delay: delay,
                alu_latency: NonZeroUsize::new(latency).unwrap(),
                wb_width: NonZeroUsize::MIN,
                ..wide_config(4, 4)
            };
            let mut cpu = one_block(config, 3, &[0x00100093, 0x00200113, 0x00408193, 0x00810213]);
            let first = (delay + latency) as u64;
            for edge in 1..=first {
                cpu.on_event(edge * 3, SourceEvent::Wake);
                assert_eq!(cpu.metrics.writebacks, u64::from(edge == first));
                assert_eq!(cpu.metrics.issued, 2 + u64::from(edge == first));
            }
            assert_eq!(cpu.metrics.writeback_stalled_cycles, 1);
            for edge in first + 1..=first * 2 + 3 {
                cpu.on_event(edge * 3, SourceEvent::Wake);
            }
            assert_eq!(cpu.arch.registers[1..5], [1, 2, 5, 10]);
            assert_eq!(cpu.metrics.writebacks, 4);
            assert!(cpu.checkpoint_ready());
        }
    }
}

#[test]
fn serial_retirement_preserves_squashed_divider_reservation() {
    let config = OutOfOrderConfig {
        issue_to_execute_delay: 1,
        divide_latency: NonZeroUsize::new(32).unwrap(),
        issue_width: NonZeroUsize::new(2).unwrap(),
        ..wide_config(4, 4)
    };
    let mut observed = false;
    let (cpu, _) = drive_with_config(
        &[
            0x00000863, 0x022140b3, 0x13, 0x13, 0x0000100f, 0x022141b3, 0, 0,
        ],
        config,
        |cpu| {
            if cpu.metrics.committed == 2 && cpu.last_event.unwrap() < 33 {
                observed = true;
                assert!(!cpu.fu_pool.idle(32));
                assert!(cpu.fu_pool.idle(33));
                assert!(!cpu.checkpoint_ready());
            }
        },
    );
    assert!(observed);
    assert_eq!(cpu.arch.registers[3], 1);
}

#[test]
fn multicycle_branch_resolves_on_completion_and_cancels_a_later_divide() {
    let config = OutOfOrderConfig {
        issue_to_execute_delay: 2,
        alu_latency: NonZeroUsize::new(3).unwrap(),
        divide_latency: NonZeroUsize::new(7).unwrap(),
        issue_width: NonZeroUsize::new(2).unwrap(),
        ..wide_config(4, 4)
    };
    let mut cpu = one_block(config, 1, &[0x00000863, 0x022140b3, 0x13, 0x13]);
    for edge in 1..=10 {
        cpu.on_event(edge, SourceEvent::Wake);
        assert_eq!(cpu.metrics.branch_redirects, u64::from(edge >= 5));
        assert_eq!(cpu.metrics.writebacks, u64::from(edge >= 5));
        if edge < 8 {
            assert!(!cpu.checkpoint_ready());
        }
    }
    assert_eq!(cpu.metrics.committed, 1);
    assert_eq!(cpu.arch.registers[1], 0);
    assert!(cpu.checkpoint_ready());
}

#[test]
fn branch_cancels_younger_execution_before_memory_side_effects() {
    let mut cpu = one_block(
        OutOfOrderConfig {
            issue_to_execute_delay: 2,
            issue_width: NonZeroUsize::new(4).unwrap(),
            ..wide_config(4, 4)
        },
        3,
        &[0x00000863, 0x00013083, 0x00213023, 0x00100113],
    );
    for edge in 1..=3 {
        let actions = cpu.on_event(edge * 3, SourceEvent::Wake);
        assert!(actions.is_empty() || actions.iter().all(|a| matches!(a, SourceAction::WakeAt(_))));
        assert_eq!(cpu.metrics.issued, 4);
        assert_eq!(cpu.metrics.branch_redirects, u64::from(edge == 3));
        assert_eq!(cpu.metrics.loads_sent, 0);
        assert_eq!(cpu.metrics.writebacks, u64::from(edge == 3));
    }
    cpu.on_event(12, SourceEvent::Wake);
    assert_eq!(cpu.metrics.committed, 1);
    assert!(cpu.checkpoint_ready());
}

#[test]
fn load_rechecks_store_order_when_execution_becomes_due() {
    let mut cpu = one_block(
        OutOfOrderConfig {
            fetch_width: NonZeroUsize::new(2).unwrap(),
            issue_to_execute_delay: 2,
            issue_width: NonZeroUsize::new(2).unwrap(),
            memory_units: NonZeroUsize::new(2).unwrap(),
            ..wide_config(2, 2)
        },
        1,
        &[0x00213023, 0x00813183],
    );
    cpu.on_event(1, SourceEvent::Wake);
    assert_eq!(cpu.metrics.issued, 2);
    cpu.lsq.mark_store_ordered(0);
    cpu.on_event(2, SourceEvent::Wake);
    cpu.on_event(3, SourceEvent::Wake);
    assert_eq!(cpu.metrics.loads_sent, 0);
    assert_eq!(cpu.metrics.committed, 1);
    for at in 4..=6 {
        wake_and_accept(&mut cpu, at);
    }
    assert_eq!(cpu.metrics.loads_sent, 1);
}

#[test]
fn rejected_data_only_stalls_fetch_on_a_shared_output() {
    use crate::memory::{CpuSource, TargetSend};
    for split in [false, true] {
        let mut cpu = one_block(OutOfOrderConfig::minimal(), 1, &[0x00013083]);
        cpu.ports.data_port = split.then_some(7);
        let mut request = cpu
            .on_event(1, SourceEvent::Wake)
            .iter()
            .find_map(submitted)
            .unwrap();
        request.source = if split { 7 } else { 0 };
        cpu.on_admission(Tick(1), &request, TargetSend::Rejected);
        cpu.pause_fetch(false);
        let fetch = cpu
            .on_event(2, SourceEvent::Wake)
            .iter()
            .find_map(submitted);
        assert_eq!(
            fetch.is_some_and(|r| matches!(r.operation, Operation::Fetch { .. })),
            split
        );
        cpu.on_admission(Tick(2), &request, TargetSend::Accepted);
        let next = cpu
            .on_event(3, SourceEvent::Wake)
            .iter()
            .find_map(submitted);
        assert_eq!(
            next.is_some_and(|r| matches!(r.operation, Operation::Fetch { .. })),
            !split
        );
    }
}

#[test]
fn delayed_memory_issue_does_not_repeatedly_schedule_a_blocked_load() {
    use crate::memory::TargetSend;
    let config = OutOfOrderConfig {
        issue_to_execute_delay: 1,
        issue_width: NonZeroUsize::MIN,
        ..wide_config(4, 4)
    };
    let mut cpu = one_block(config, 1, &[0x00013083, 0x00813183, 0x13, 0x13]);
    cpu.on_event(1, SourceEvent::Wake);
    let first = cpu
        .on_event(2, SourceEvent::Wake)
        .iter()
        .find_map(submitted)
        .unwrap();
    cpu.on_admission(Tick(2), &first, TargetSend::Rejected);
    for edge in 3..=6 {
        let actions = cpu.on_event(edge, SourceEvent::Wake);
        assert!(actions.iter().find_map(submitted).is_none());
        assert_eq!(cpu.metrics.memory_unit_cycles, 2);
    }
    cpu.on_admission(Tick(6), &first, TargetSend::Accepted);
    cpu.on_event(7, SourceEvent::Wake);
    let next = cpu
        .on_event(8, SourceEvent::Wake)
        .iter()
        .find_map(submitted)
        .unwrap();
    assert_eq!(next.address.0, 264);
}

#[test]
fn rejected_load_blocks_younger_requests_without_reissuing_the_address() {
    use crate::memory::TargetSend;
    let config = OutOfOrderConfig {
        issue_width: NonZeroUsize::MIN,
        ..wide_config(4, 4)
    };
    let mut cpu = one_block(config, 1, &[0x00013083, 0x00813183, 0x13, 0x13]);
    let first = cpu
        .on_event(1, SourceEvent::Wake)
        .iter()
        .find_map(submitted)
        .unwrap();
    assert_eq!(first.address.0, 256);
    for edge in 1..=3 {
        cpu.on_admission(Tick(edge), &first, TargetSend::Rejected);
        let actions = cpu.on_event(edge + 1, SourceEvent::Wake);
        assert!(actions.iter().find_map(submitted).is_none());
        assert_eq!(cpu.metrics.loads_sent, 0);
        assert_eq!(cpu.metrics.memory_unit_cycles, 1);
    }
    cpu.on_admission(Tick(4), &first, TargetSend::Accepted);
    let second = cpu
        .on_event(5, SourceEvent::Wake)
        .iter()
        .find_map(submitted)
        .unwrap();
    assert_eq!(second.address.0, 264);
    assert_ne!(first.id, second.id);
    assert_eq!(cpu.metrics.loads_sent, 1);
    assert_eq!(cpu.metrics.memory_unit_cycles, 2);
}

#[test]
fn issued_load_keeps_its_slot_until_execution_and_writeback() {
    let mut cpu = one_block(
        OutOfOrderConfig {
            issue_to_execute_delay: 3,
            ..OutOfOrderConfig::minimal()
        },
        3,
        &[0x00013083],
    );
    for edge in 1..=4 {
        wake_and_accept(&mut cpu, edge * 3);
        assert_eq!(cpu.metrics.issued, 1);
        assert_eq!(cpu.metrics.loads_sent, u64::from(edge == 4));
        assert_eq!(cpu.iq_used(), 1);
        assert!(!cpu.checkpoint_ready());
    }
}

#[test]
fn empty_ooo_configuration_uses_the_riscv_o3_profile() {
    let cfg: OutOfOrderConfig = serde_json::from_str("{}").unwrap();
    assert_eq!(cfg.fetch_width.get(), 8);
    assert_eq!(cfg.fetch_buffer_bytes.get(), 64);
    assert_eq!(cfg.rob_entries.get(), 192);
    assert_eq!((cfg.btb_entries, cfg.return_stack_entries), (4096, 16));
    assert_eq!((cfg.direction_entries, cfg.history_bits), (8192, 13));
    assert!(matches!(
        cfg.direction_predictor,
        DirectionPredictorKind::Tournament
    ));
    let mut cpu = one_block(cfg, 1, &[0x13; 16]);
    for at in 1..=12 {
        cpu.on_event(at, SourceEvent::Wake);
    }
    assert_eq!(cpu.metrics.committed, 8);
    assert!(cpu.checkpoint_ready());
}

#[test]
fn speculative_call_changes_return_prediction_until_older_redirect() {
    let config = OutOfOrderConfig {
        btb_entries: 64,
        return_stack_entries: 1,
        history_bits: 4,
        direction_entries: 16,
        issue_to_execute_delay: 3,
        ..wide_config(4, 4)
    };
    let mut cpu = one_block(config, 1, &[0x004000ef, 0x00000863, 0x018000ef, 0x13]);
    let ret = Decoded::new(0x00008067);
    let predicted = |cpu: &OutOfOrderCore| cpu.predictor.lookup_decoded(32, &ret);
    assert!(!predicted(&cpu).hit);
    assert!(predicted(&cpu).ras);
    assert_eq!(predicted(&cpu).next, 12);
    cpu.on_event(1, SourceEvent::Wake);
    assert_eq!(cpu.metrics.committed, 0);
    assert_eq!(predicted(&cpu).next, 12);
    for edge in 2..=8 {
        cpu.on_event(edge, SourceEvent::Wake);
    }
    assert_eq!(cpu.metrics.committed, 2);
    assert_eq!(predicted(&cpu).next, 4);
    assert_eq!(cpu.predictor.history_value(), 3);
    assert!(cpu.checkpoint_ready());
}

#[test]
fn equal_target_repairs_history_without_refetching_younger_controls() {
    for (first, history) in [(0x00000263, 2), (0x004000ef, 2)] {
        let config = OutOfOrderConfig {
            direction_predictor: DirectionPredictorKind::Tournament,
            direction_entries: 8,
            history_bits: 3,
            return_stack_entries: 2,
            ..wide_config(4, 4)
        };
        let mut cpu = one_block(config, 1, &[first, 0x00001263, 0x13, 0x13]);
        for edge in 1..=12 {
            cpu.on_event(edge, SourceEvent::Wake);
        }
        assert_eq!(cpu.metrics.branch_redirects, 0);
        assert_eq!(cpu.metrics.committed, 4);
        assert_eq!(cpu.predictor.history_value(), history);
        assert!(cpu.checkpoint_ready());
    }
}

#[test]
fn taken_jump_to_fallthrough_ends_fetch_and_advances_history_once() {
    let config = OutOfOrderConfig {
        fetch_width: NonZeroUsize::new(2).unwrap(),
        fetch_buffer_bytes: NonZeroUsize::new(8).unwrap(),
        ..OutOfOrderConfig::default()
    };
    let mut cpu = OutOfOrderCore::configured(
        ArchState::new(0, 256).with_trace(true),
        CpuClock::new(Tick(1)).unwrap(),
        config,
    );
    cpu.predictor.train_without_history(
        0,
        true,
        4,
        false,
        cpu.predictor.lookup(0),
        ReturnStackAction::None,
    );
    let actions = cpu.on_event(0, SourceEvent::Wake);
    let SourceAction::Send {
        id,
        operation: Operation::Fetch { size: 8 },
        ..
    } = actions[0]
    else {
        panic!()
    };
    cpu.pause_fetch(true);
    cpu.on_event(
        1,
        SourceEvent::Response(Response {
            source: 0,
            id,
            result: ResponseResult::ReadData(0x000000130040006fu64.to_le_bytes().to_vec().into()),
        }),
    );
    cpu.on_event(1, SourceEvent::Wake);
    assert_eq!(cpu.metrics.fetched, 1);
    assert_eq!(cpu.predictor.history_value(), 1);
    for edge in 2..=12 {
        cpu.on_event(edge, SourceEvent::Wake);
    }
    assert_eq!(cpu.arch.pc, 4);
    assert_eq!(cpu.metrics.branch_redirects, 0);
    assert_eq!(cpu.committed_history, 1);
    assert!(cpu.checkpoint_ready());
}

#[test]
fn remapped_non_control_word_ignores_a_stale_taken_target() {
    for width in [1, 8] {
        let config = OutOfOrderConfig {
            fetch_width: NonZeroUsize::new(width).unwrap(),
            fetch_depth: NonZeroUsize::new(16).unwrap(),
            fetch_buffer_bytes: NonZeroUsize::new(32).unwrap(),
            btb_entries: 64,
            ..OutOfOrderConfig::default()
        };
        let mut cpu = OutOfOrderCore::configured(
            ArchState::new(0, 256).with_trace(true),
            CpuClock::new(Tick(1)).unwrap(),
            config,
        );
        let prediction = cpu.predictor.lookup(0);
        cpu.predictor.train_without_history(
            0,
            true,
            64,
            false,
            prediction,
            ReturnStackAction::None,
        );
        assert_eq!(cpu.predictor.lookup(0).next, 64);
        let actions = cpu.on_event(0, SourceEvent::Wake);
        let SourceAction::Send {
            id,
            operation: Operation::Fetch { size },
            ..
        } = actions[0]
        else {
            panic!()
        };
        let bytes = 0x13u32.to_le_bytes().repeat(size / 4);
        cpu.on_event(
            1,
            SourceEvent::Response(Response {
                source: 0,
                id,
                result: ResponseResult::ReadData(bytes.into()),
            }),
        );
        let actions = cpu.on_event(1, SourceEvent::Wake);
        let mut actions = actions;
        for edge in 2..=size / (width * 4) {
            assert!(
                !actions
                    .iter()
                    .any(|a| matches!(a, SourceAction::Send { .. }))
            );
            actions = cpu.on_event(edge as u64, SourceEvent::Wake);
        }
        assert!(matches!(actions[0], SourceAction::Send {address, ..} if address.0 == size as u64));
    }
}

pub(super) fn one_block(config: OutOfOrderConfig, period: u64, words: &[u32]) -> OutOfOrderCore {
    let config = OutOfOrderConfig {
        fetch_buffer_bytes: NonZeroUsize::new(std::mem::size_of_val(words)).unwrap(),
        ..config
    };
    let mut cpu = OutOfOrderCore::configured(
        ArchState::new(0, 256).with_trace(true),
        CpuClock::new(Tick(period)).unwrap(),
        config,
    );
    let actions = cpu.on_event(0, SourceEvent::Wake);
    let SourceAction::Send {
        id,
        operation: Operation::Fetch { size },
        ..
    } = actions[0]
    else {
        panic!()
    };
    let bytes = words
        .iter()
        .flat_map(|word| word.to_le_bytes())
        .collect::<Vec<_>>();
    assert_eq!(size, bytes.len());
    cpu.pause_fetch(true);
    cpu.on_event(
        1,
        SourceEvent::Response(Response {
            source: 0,
            id,
            result: ResponseResult::ReadData(bytes.into()),
        }),
    );
    cpu
}

#[test]
fn one_budget_per_edge() {
    let mut cpu = one_block(OutOfOrderConfig::minimal(), 3, &[0x00100093]);
    cpu.on_event(3, SourceEvent::Wake);
    assert!(cpu.on_event(3, SourceEvent::Wake).is_empty());
    assert_eq!(cpu.metrics.cycles, 2);
    assert_eq!(cpu.pending_writebacks.len(), 1);
}

#[test]
fn forward_visibility_at_each_edge() {
    for period in [1, 3] {
        for delay in 0..=2 {
            for [fetch, decode, rename, commit] in [
                [delay, 0, 0, 0],
                [0, delay, 0, 0],
                [0, 0, delay, 0],
                [0, 0, 0, delay],
            ] {
                let config = OutOfOrderConfig {
                    fetch_to_decode_delay: fetch,
                    decode_to_rename_delay: decode,
                    rename_to_iew_delay: rename,
                    iew_to_commit_delay: commit,
                    ..OutOfOrderConfig::minimal()
                };
                let mut cpu = one_block(config, period, &[0x00100093]);
                let decoded = 1 + fetch;
                let renamed = decoded + decode;
                let issued = renamed + rename;
                let retired = issued + 1 + commit + usize::from(commit > 0);
                for edge in 1..=retired {
                    cpu.on_event(edge as u64 * period, SourceEvent::Wake);
                    assert_eq!(cpu.fetch_queue.len(), usize::from(edge < decoded));
                    assert_eq!(
                        cpu.decode_queue.len(),
                        usize::from((decoded..renamed).contains(&edge))
                    );
                    assert_eq!(
                        cpu.dispatch_queue.len(),
                        usize::from((renamed..issued).contains(&edge))
                    );
                    assert_eq!(cpu.pending_writebacks.len(), usize::from(edge == issued));
                    assert_eq!(cpu.metrics.committed, u64::from(edge == retired));
                }
                assert_eq!(cpu.arch.commits[0].at, retired as u64 * period);
                assert!(cpu.checkpoint_ready());
            }
        }
    }
}

#[test]
fn decode_corrects_jal_before_issue_and_discards_the_outstanding_fetch() {
    for late in [2, 3, 5] {
        let config = OutOfOrderConfig {
            fetch_depth: NonZeroUsize::new(16).unwrap(),
            decode_to_rename_delay: 2,
            issue_to_execute_delay: 2,
            ..wide_config(4, 4)
        };
        let mut cpu = one_block(config, 1, &[0x00500193, 0x014000ef, 0x00600213, 0x00700293]);
        cpu.pause_fetch(false);
        let stale = cpu.on_event(1, SourceEvent::Wake);
        let SourceAction::Send {
            id,
            address,
            operation: Operation::Fetch { size },
            ..
        } = stale[0]
        else {
            panic!()
        };
        assert_eq!(address.0, 16);
        assert_eq!(cpu.metrics.decoded, 2);
        assert_eq!(cpu.metrics.dispatched, 0);
        assert_eq!(cpu.metrics.branch_redirects, 1);
        for edge in 2..=12 {
            if edge == late {
                cpu.on_event(
                    edge,
                    SourceEvent::Response(Response {
                        source: 0,
                        id,
                        result: ResponseResult::ReadData(
                            0x00900213u32.to_le_bytes().repeat(size / 4).into(),
                        ),
                    }),
                );
            }
            let actions = cpu.on_event(edge, SourceEvent::Wake);
            for action in actions {
                if let SourceAction::Send {
                    id,
                    address,
                    operation: Operation::Fetch { size },
                    ..
                } = action
                {
                    assert_eq!((edge, address.0), (3, 16));
                    cpu.pause_fetch(true);
                    cpu.on_event(
                        edge,
                        SourceEvent::Response(Response {
                            source: 0,
                            id,
                            result: ResponseResult::ReadData(
                                0x00120213u32.to_le_bytes().repeat(size / 4).into(),
                            ),
                        }),
                    );
                }
            }
        }
        assert_eq!(cpu.metrics.branch_redirects, 1);
        assert_eq!(
            cpu.arch.commits.iter().map(|c| c.pc).collect::<Vec<_>>(),
            [0, 4, 24, 28]
        );
        assert_eq!(cpu.arch.registers[1], 8);
        assert_eq!(cpu.arch.registers[3..6], [5, 2, 0]);
        assert!(cpu.checkpoint_ready());
    }
}

#[test]
fn older_branch_overrides_decode_redirect_during_rename_recovery() {
    for decode_width in [2, 4] {
        let config = OutOfOrderConfig {
            decode_width: NonZeroUsize::new(decode_width).unwrap(),
            issue_queue_entries: NonZeroUsize::MIN,
            issue_to_execute_delay: 2,
            iew_to_commit_delay: 1,
            commit_to_fetch_delay: 1,
            ..wide_config(4, 4)
        };
        let mut cpu = one_block(config, 1, &[0x00000863, 0x00100193, 0x018000ef, 0x13]);
        for edge in 1..=3 {
            cpu.on_event(edge, SourceEvent::Wake);
        }
        assert_eq!(cpu.metrics.branch_redirects, 2);
        cpu.pause_fetch(false);
        for edge in 4..=6 {
            let actions = cpu.on_event(edge, SourceEvent::Wake);
            if edge == 4 {
                assert_eq!(
                    cpu.fetch_pending.front().map(|pending| pending.pc),
                    (decode_width == 4).then_some(32)
                );
            } else if edge == 5 {
                assert_eq!(
                    actions
                        .iter()
                        .any(|action| matches!(action, SourceAction::WithdrawIfPending { .. })),
                    decode_width == 4
                );
                assert!(cpu.fetch_pending.is_empty());
            } else {
                assert!(
                    matches!(actions[0], SourceAction::Send { address, .. } if address.0 == 16)
                );
            }
        }
        assert_eq!(cpu.arch.registers[1..4], [0, 256, 0]);
        assert_eq!(cpu.metrics.committed, 1);
    }
}

#[test]
fn branch_restart_waits_for_commit_squash_while_rename_is_blocked() {
    for (to_commit, to_fetch) in [(1, 1), (3, 1), (1, 3)] {
        let config = OutOfOrderConfig {
            issue_queue_entries: NonZeroUsize::MIN,
            issue_to_execute_delay: 1,
            iew_to_commit_delay: to_commit,
            commit_to_fetch_delay: to_fetch,
            iew_to_fetch_delay: 1,
            ..wide_config(4, 4)
        };
        let mut cpu = one_block(config, 3, &[0x02000063, 0x00500193, 0x00600213, 0x00700293]);
        for edge in 1..=2 {
            cpu.on_event(edge * 3, SourceEvent::Wake);
        }
        assert_eq!(cpu.metrics.branch_redirects, 1);
        cpu.pause_fetch(false);
        let restart = 2 + (to_commit + to_fetch) as u64 + 1;
        for edge in 3..=restart {
            let actions = cpu.on_event(edge * 3, SourceEvent::Wake);
            let targets: Vec<_> = actions
                .into_iter()
                .filter_map(|a| match a {
                    SourceAction::Send {
                        address,
                        operation: Operation::Fetch { .. },
                        ..
                    } => Some(address.0),
                    _ => None,
                })
                .collect();
            if edge == restart {
                assert_eq!(targets, [32]);
            } else if edge == 3 {
                assert_eq!(targets, [16]);
            } else {
                assert!(targets.is_empty(), "early fetch at edge {edge}");
            }
        }
        assert_eq!(cpu.arch.registers[3..6], [0; 3]);
    }
}

#[test]
fn redirect_visibility_respects_fetch_phase() {
    for period in [1, 3] {
        for delay in 0..=2 {
            for (word, target) in [(0x00000463, 8), (0x0000100f, 4)] {
                let config = OutOfOrderConfig {
                    iew_to_fetch_delay: if target == 8 { delay } else { 0 },
                    commit_to_fetch_delay: delay,
                    ..OutOfOrderConfig::minimal()
                };
                let mut cpu = one_block(config, period, &[word]);
                let actions = cpu.on_event(period, SourceEvent::Wake);
                let resolved = if target == 4 {
                    let SourceAction::SynchronizeInstructions { id } = actions[0] else {
                        panic!()
                    };
                    cpu.on_event(
                        2 * period,
                        SourceEvent::Response(Response {
                            source: 0,
                            id,
                            result: ResponseResult::WriteAck,
                        }),
                    );
                    cpu.on_event(2 * period, SourceEvent::Wake);
                    2
                } else {
                    1
                };
                cpu.pause_fetch(false);
                let restart = resolved
                    + if target == 8 {
                        delay as u64 + 1
                    } else {
                        (delay as u64).max(1)
                    };
                for edge in resolved + 1..=restart {
                    let actions = cpu.on_event(edge * period, SourceEvent::Wake);
                    assert_eq!(actions.iter().any(|a|matches!(a,SourceAction::Send {address,operation:Operation::Fetch{..},..} if address.0==target)),edge==restart);
                }
            }
        }
    }
}

fn wide_config(rename: usize, dispatch: usize) -> OutOfOrderConfig {
    let four = NonZeroUsize::new(4).unwrap();
    OutOfOrderConfig {
        fetch_depth: four,
        fetch_width: four,
        decode_width: four,
        rename_width: NonZeroUsize::new(rename).unwrap(),
        dispatch_width: NonZeroUsize::new(dispatch).unwrap(),
        ..OutOfOrderConfig::minimal()
    }
}

#[test]
fn busy_alu_is_skipped_once_while_an_independent_multiply_issues() {
    let config = OutOfOrderConfig {
        issue_width: NonZeroUsize::new(4).unwrap(),
        alu_units: NonZeroUsize::MIN,
        ..wide_config(4, 4)
    };
    let mut cpu = one_block(config, 1, &[0x00100093, 0x00200113, 0x00300193, 0x02000233]);
    for (edge, issued, waits, queued) in [(1, 2, 1, 2), (2, 3, 2, 1), (3, 4, 2, 0)] {
        cpu.on_event(edge, SourceEvent::Wake);
        assert_eq!(cpu.metrics.issued, issued);
        assert_eq!(cpu.metrics.fu_wait_events, waits);
        assert_eq!(cpu.iq.len(), queued);
    }
    cpu.on_event(4, SourceEvent::Wake);
    assert_eq!(cpu.arch.registers[1..4], [1, 2, 3]);
    assert!(cpu.checkpoint_ready());
}

#[test]
fn issue_width_and_age_apply_again_when_a_multiply_wakes_both_sources() {
    for period in [1, 3] {
        let config = OutOfOrderConfig {
            issue_width: NonZeroUsize::MIN,
            multiply_latency: NonZeroUsize::new(2).unwrap(),
            ..wide_config(4, 4)
        };
        let mut cpu = one_block(
            config,
            period,
            &[0x022100b3, 0x001081b3, 0x02215233, 0x00700293],
        );
        for (edge, issued, written, retired) in [
            (1, 1, 0, 0),
            (2, 2, 0, 0),
            (3, 3, 2, 1),
            (4, 4, 3, 3),
            (5, 4, 4, 4),
        ] {
            cpu.on_event(edge * period, SourceEvent::Wake);
            assert_eq!(cpu.metrics.issued, issued);
            assert_eq!(cpu.metrics.writebacks, written);
            assert_eq!(cpu.metrics.committed, retired);
        }
        assert_eq!(cpu.arch.registers[3..6], [131072, 1, 7]);
        assert!(cpu.checkpoint_ready());
    }
}

#[test]
fn blocked_store_does_not_consume_width_or_retry_after_younger_alu_issue() {
    let config = OutOfOrderConfig {
        memory_units: NonZeroUsize::MIN,
        issue_width: NonZeroUsize::new(4).unwrap(),
        ..wide_config(4, 4)
    };
    let mut cpu = one_block(config, 1, &[0x00213023, 0x00213423, 0x00100093, 0x00300193]);
    cpu.on_event(1, SourceEvent::Wake);
    assert_eq!(cpu.metrics.issued, 3);
    assert_eq!(cpu.metrics.fu_wait_events, 1);
    assert!(cpu.iq.is_empty());
    cpu.on_event(2, SourceEvent::Wake);
    assert_eq!(cpu.metrics.issued, 4);
    assert_eq!(cpu.metrics.fu_wait_events, 1);
}

#[test]
fn asymmetric_stage_widths() {
    for (rename, dispatch, expected) in [(4, 1, [3, 2, 1, 0]), (1, 4, [0, 0, 0, 0])] {
        let mut cpu = one_block(wide_config(rename, dispatch), 1, &[0x13; 4]);
        for (index, remaining) in expected.into_iter().enumerate() {
            cpu.on_event(index as u64 + 1, SourceEvent::Wake);
            assert_eq!(cpu.metrics.dispatched, ((index + 1) * rename).min(4) as u64);
            assert_eq!(cpu.dispatch_queue.len(), remaining);
        }
        cpu.on_event(5, SourceEvent::Wake);
        assert_eq!(cpu.metrics.committed, 4);
        assert!(cpu.checkpoint_ready());
    }
}

#[test]
fn dispatch_consumes_mature_backlog_across_iq_and_lsq() {
    let config = OutOfOrderConfig {
        rename_to_iew_delay: 3,
        ..wide_config(1, 4)
    };
    let mut cpu = one_block(config, 1, &[0x13, 0x00013083, 0x00213423, 0x13]);
    for at in 1..=4 {
        cpu.fetch_step(at, &mut Vec::new());
        cpu.decode_step(at);
        cpu.rename_step(at);
    }
    assert_eq!(cpu.dispatch_queue.len(), 4);
    assert!(!cpu.dispatch_queue.has_space());
    assert_eq!(cpu.queued_memory(MemoryKind::Load), 1);
    assert_eq!(cpu.queued_memory(MemoryKind::Store), 1);
    assert_eq!(cpu.iq_used(), 4);
    cpu.iew_dispatch_step(7);
    assert!(cpu.dispatch_queue.is_empty());
    assert_eq!(cpu.iq.len(), 2);
    assert_eq!(cpu.lsq.len_loads(), 1);
    assert_eq!(cpu.lsq.len_stores(), 1);
}

#[test]
fn redirect_cancels_undispatched_reservations() {
    let mut cpu = one_block(
        wide_config(4, 1),
        1,
        &[0x00000863, 0x00013083, 0x00213423, 0x00100093],
    );
    cpu.on_event(1, SourceEvent::Wake);
    assert_eq!(cpu.metrics.dispatched, 4);
    assert_eq!(cpu.rob.len(), 1);
    assert!(cpu.dispatch_queue.is_empty());
    assert!(cpu.lsq.is_empty());
    assert_eq!(
        cpu.rename.available(),
        cpu.config.physical_registers.get() - 32
    );
    cpu.on_event(2, SourceEvent::Wake);
    assert_eq!(cpu.arch.pc, 16);
    assert!(cpu.checkpoint_ready());
}

#[test]
fn fetch_backlog_shares_one_delivery_budget() {
    let mut cpu = one_block(OutOfOrderConfig::minimal(), 1, &[0x13]);
    assert!(cpu.ftq.push(FetchTarget {
        instructions: VecDeque::from([Fetched {
            pc: 4,
            prediction: cpu.predictor.lookup(4),
            word: Ok(0x13),
            history_before: HistoryMark::default()
        }])
    }));
    for at in 1..=2 {
        cpu.fetch_step(at, &mut Vec::new());
        assert_eq!(cpu.fetch_queue.len(), at as usize);
        assert_eq!(cpu.ftq.instructions_len(), 2 - at as usize);
    }
}

#[test]
fn marked_rob_entries_wait_behind_live_head_without_spending_commit_width() {
    for width in [1, 2] {
        let config = OutOfOrderConfig {
            commit_width: NonZeroUsize::new(width).unwrap(),
            alu_latency: NonZeroUsize::new(3).unwrap(),
            rob_entries: NonZeroUsize::new(4).unwrap(),
            commit_to_rename_delay: 2,
            ..wide_config(4, 4)
        };
        let mut cpu = one_block(config, 1, &[0x00000863, 0x00100093, 0x00200093, 0x00300093]);
        let removed = if width == 1 { 5 } else { 4 };
        for edge in 1..=removed + 2 {
            cpu.on_event(edge, SourceEvent::Wake);
            assert_eq!(cpu.metrics.squashed, 3);
            assert_eq!(cpu.metrics.committed, u64::from(edge >= 4));
            assert_eq!(
                cpu.rob.resident(edge),
                if edge < 4 {
                    4
                } else if edge < removed {
                    3
                } else {
                    0
                }
            );
            assert_eq!(
                cpu.rename_rob(),
                usize::from(edge < 6) + 3 * usize::from(edge < removed + 2)
            );
            assert_eq!(cpu.checkpoint_ready(), edge == removed + 2);
        }
        assert_eq!(cpu.arch.registers[1], 0);
    }
}

#[test]
fn squash_reclaims_at_most_one_destination_per_edge() {
    let config = OutOfOrderConfig {
        squash_width: NonZeroUsize::new(1),
        ..wide_config(4, 1)
    };
    let mut cpu = one_block(config, 1, &[0x00000863, 0x00100093, 0x00200093, 0x00300093]);
    for at in 1..=3 {
        cpu.on_event(at, SourceEvent::Wake);
        assert_eq!(cpu.metrics.invalidated, 3);
        assert_eq!(cpu.metrics.squashed, at);
        assert_eq!(cpu.rename.available(), 29 + at as usize);
        assert_eq!(cpu.metrics.committed, 0);
        assert_eq!(cpu.rob.resident(at), 4);
        assert_eq!(cpu.rename.mapping(0), 0);
        assert!(cpu.save_cpu().is_err());
    }
    cpu.on_event(4, SourceEvent::Wake);
    assert_eq!(cpu.metrics.committed, 1);
    assert_eq!(cpu.rob.resident(4), 0);
    assert_eq!(cpu.rename.mapping(1), 1);
    assert_eq!(cpu.arch.pc, 16);
    assert_eq!(cpu.arch.registers[1], 0);
    cpu.save_cpu().unwrap();
}

fn renamed_window() -> OutOfOrderCore {
    let eight = NonZeroUsize::new(8).unwrap();
    let config = OutOfOrderConfig {
        fetch_depth: eight,
        fetch_width: eight,
        decode_width: eight,
        fetch_buffer_bytes: NonZeroUsize::new(32).unwrap(),
        squash_width: NonZeroUsize::new(2),
        ..wide_config(6, 6)
    };
    let mut cpu = one_block(config, 1, &[0x00100093; 8]);
    cpu.rob.start_at(20);
    cpu.fetch_step(1, &mut Vec::new());
    cpu.decode_step(1);
    cpu.rename_step(1);
    cpu.iew_dispatch_step(1);
    assert_eq!(cpu.rob.sequences(), [20, 21, 22, 23, 24, 25]);
    cpu
}

#[test]
fn redirect_boundaries_release_exactly_the_invalid_suffix() {
    for (seq, replay, count) in [
        (25, false, 0usize),
        (24, false, 1),
        (23, false, 2),
        (22, false, 3),
        (22, true, 4),
    ] {
        let mut cpu = renamed_window();
        let redirect = if replay {
            Redirect::Replay
        } else {
            Redirect::Branch { target: 64 }
        };
        let mapping = cpu.rob[&(25 - count as u64)].rd_phys.unwrap();
        cpu.redirect(seq, redirect, 1);
        assert_eq!(cpu.fetch_pc, if replay { 8 } else { 64 });
        assert_eq!(cpu.rob.pending_squashes(), count);
        assert_eq!(cpu.iq.len(), 6 - count);
        assert_eq!(cpu.rob.len(), 6 - count);
        for round in 1..=count.div_ceil(2) {
            cpu.reclaim_step();
            let released = (round * 2).min(count);
            assert_eq!(cpu.rename.available(), 26 + released);
            assert_eq!(cpu.rob.pending_squashes(), count - released);
        }
        cpu.reclaim_step();
        assert_eq!(cpu.metrics.squash_cycles, count.div_ceil(2) as u64);
        assert_eq!(cpu.metrics.squashed, count as u64);
        assert_eq!(cpu.rename.mapping(1), mapping);
    }
}

#[test]
fn older_redirect_extends_recovery_and_ignores_invalid_sources() {
    let mut cpu = renamed_window();
    let mapping = cpu.rob[&21].rd_phys.unwrap();
    cpu.redirect(22, Redirect::Branch { target: 64 }, 1);
    cpu.reclaim_step();
    cpu.redirect(21, Redirect::Branch { target: 128 }, 2);
    cpu.redirect(24, Redirect::Branch { target: 256 }, 2);
    assert_eq!(cpu.fetch_pc, 128);
    cpu.reclaim_step();
    assert_eq!(cpu.metrics.squashed, 4);
    assert_eq!(cpu.metrics.squash_cycles, 2);
    assert_eq!(cpu.rename.mapping(1), mapping);
    assert_eq!(cpu.rename.available(), 30);
    assert_eq!(cpu.rob.sequences(), [20, 21]);
    assert!(!cpu.rob.squashing());
}

#[test]
fn parallel_dividers_accept_one_instruction_each() {
    let config = OutOfOrderConfig {
        divide_latency: NonZeroUsize::new(3).unwrap(),
        multiply_divide_units: NonZeroUsize::new(2).unwrap(),
        issue_width: NonZeroUsize::new(4).unwrap(),
        ..wide_config(4, 4)
    };
    let mut cpu = one_block(config, 1, &[0x020040b3; 4]);
    for edge in 1..=7 {
        cpu.on_event(edge, SourceEvent::Wake);
        assert_eq!(cpu.iq.len(), if edge < 4 { 2 } else { 0 });
    }
    assert_eq!(cpu.metrics.committed, 4);
    assert_eq!(cpu.metrics.multiply_divide_unit_cycles, 12);
    assert_eq!(cpu.metrics.issued, 4);
    assert_eq!(cpu.metrics.iew_dispatched, 4);
    assert_eq!(cpu.metrics.decoded, 4);
    assert_eq!(cpu.metrics.fetched, 4);
    assert_eq!(cpu.metrics.issue_idle_cycles, 4);
    assert_eq!(cpu.metrics.issue_stalled_cycles, 2);
}

#[test]
fn occupancy_buckets_partition_every_sample() {
    let mut metrics = OutOfOrderMetrics::default();
    for count in [0, 1, 2, 3, 4, 5, 8, 9, 16, 17, 32, 33, 64, 65, usize::MAX] {
        metrics.cycles += 1;
        metrics.observe(count, count, count, count, count, count);
    }
    for bins in [
        metrics.rob_occupancy,
        metrics.issue_queue_occupancy,
        metrics.load_queue_occupancy,
        metrics.store_queue_occupancy,
        metrics.store_buffer_occupancy,
        metrics.fetch_queue_occupancy,
    ] {
        assert_eq!(bins, [1, 1, 1, 1, 1, 2, 2, 2, 2, 2]);
        assert_eq!(bins.iter().sum::<u64>(), metrics.cycles);
    }
}

#[test]
fn decode_stall_holds_returned_fetches_until_older_instructions_pass() {
    for early in [false, true] {
        let config = OutOfOrderConfig {
            fetch_depth: NonZeroUsize::new(32).unwrap(),
            fetch_width: NonZeroUsize::new(2).unwrap(),
            decode_width: NonZeroUsize::new(2).unwrap(),
            issue_queue_entries: NonZeroUsize::MIN,
            ..wide_config(2, 2)
        };
        let mut cpu = one_block(config, 1, &[0x00013083, 0x00500193]);
        cpu.pause_fetch(false);
        let mut load = None;
        for edge in 1..=if early { 2 } else { 1 } {
            for action in cpu.on_event(edge, SourceEvent::Wake) {
                if let SourceAction::Send { id, operation, .. } = action {
                    match operation {
                        Operation::Fetch { size: 8 } => {
                            if !early {
                                cpu.on_event(2, SourceEvent::Wake);
                            }
                            cpu.on_event(
                                if early { edge + 1 } else { 3 },
                                SourceEvent::Response(Response {
                                    source: 0,
                                    id,
                                    result: ResponseResult::ReadData(
                                        0x0011819300118193u64.to_le_bytes().to_vec().into(),
                                    ),
                                }),
                            );
                        }
                        Operation::Read { .. } => load = Some(id),
                        _ => panic!(),
                    }
                }
            }
        }
        cpu.pause_fetch(true);
        let held = if early { 4 } else { 2 };
        for edge in 3..=4 {
            cpu.on_event(edge, SourceEvent::Wake);
            assert_eq!(cpu.metrics.fetched, held);
            assert_eq!(cpu.metrics.decoded, 2);
        }
        cpu.on_event(
            5,
            SourceEvent::Response(Response {
                source: 0,
                id: load.unwrap(),
                result: ResponseResult::ReadData(41u64.to_le_bytes().to_vec().into()),
            }),
        );
        for edge in 5..=12 {
            cpu.on_event(edge, SourceEvent::Wake);
            assert_eq!(cpu.metrics.fetched, if edge < 7 { held } else { held + 2 });
        }
        assert_eq!(cpu.metrics.committed, held + 2);
        assert_eq!(cpu.arch.registers[3], held + 5);
        assert!(cpu.checkpoint_ready());
    }
}

#[test]
fn rename_stall_stops_decode_until_the_backlog_drains() {
    for depth in [16, 32, 64] {
        let config = OutOfOrderConfig {
            issue_queue_entries: NonZeroUsize::MIN,
            fetch_depth: NonZeroUsize::new(depth).unwrap(),
            decode_width: NonZeroUsize::new(2).unwrap(),
            ..wide_config(2, 2)
        };
        let mut cpu = one_block(config, 1, &[0x00013083, 0x00500193, 0x00600213, 0x00700293]);
        let actions = cpu.on_event(1, SourceEvent::Wake);
        let id = actions
            .iter()
            .find_map(|action| match action {
                SourceAction::Send {
                    id,
                    operation: Operation::Read { .. },
                    ..
                } => Some(*id),
                _ => None,
            })
            .unwrap();
        for edge in 2..=4 {
            cpu.on_event(edge, SourceEvent::Wake);
            assert_eq!(cpu.metrics.decoded, 2);
            assert_eq!(cpu.metrics.dispatched, 1);
        }
        cpu.on_event(
            5,
            SourceEvent::Response(Response {
                source: 0,
                id,
                result: ResponseResult::ReadData(41u64.to_le_bytes().to_vec().into()),
            }),
        );
        cpu.on_event(5, SourceEvent::Wake);
        assert_eq!(cpu.metrics.decoded, 2);
        assert_eq!(cpu.metrics.dispatched, 2);
        cpu.on_event(6, SourceEvent::Wake);
        assert_eq!(cpu.metrics.decoded, 4);
        for edge in 7..=10 {
            cpu.on_event(edge, SourceEvent::Wake);
        }
        assert_eq!(cpu.metrics.committed, 4);
        assert_eq!(cpu.arch.registers[3..6], [5, 6, 7]);
        assert!(cpu.checkpoint_ready());
    }
}

#[test]
fn one_iq_slot_blocks_independent_alu_until_load_writeback() {
    let config = OutOfOrderConfig {
        issue_queue_entries: NonZeroUsize::MIN,
        issue_width: NonZeroUsize::new(4).unwrap(),
        iew_to_commit_delay: 3,
        ..wide_config(4, 4)
    };
    let mut cpu = one_block(config, 1, &[0x00013083, 0x00500193, 0x00600213, 0x00700293]);
    let actions = cpu.on_event(1, SourceEvent::Wake);
    let id = actions
        .iter()
        .find_map(|action| match action {
            SourceAction::Send {
                id,
                operation: Operation::Read { .. },
                ..
            } => Some(*id),
            _ => None,
        })
        .unwrap();
    for edge in 2..=4 {
        cpu.on_event(edge, SourceEvent::Wake);
        assert_eq!(cpu.metrics.dispatched, 1);
        assert_eq!(cpu.metrics.issued, 1);
    }
    cpu.on_event(
        5,
        SourceEvent::Response(Response {
            source: 0,
            id,
            result: ResponseResult::ReadData(41u64.to_le_bytes().to_vec().into()),
        }),
    );
    cpu.on_event(5, SourceEvent::Wake);
    assert_eq!(cpu.metrics.issued, 2);
    assert_eq!(cpu.metrics.committed, 0);
    assert_eq!(cpu.lsq.len_loads(), 1);
    for edge in 6..=12 {
        cpu.on_event(edge, SourceEvent::Wake);
    }
    assert_eq!(cpu.arch.registers[1], 41);
    assert_eq!(cpu.arch.registers[3..6], [5, 6, 7]);
    assert!(cpu.checkpoint_ready());
}

#[test]
fn retired_write_is_counted_only_when_the_first_hop_accepts() {
    use crate::memory::{CpuSource, TargetSend};
    let mut cpu = one_block(OutOfOrderConfig::minimal(), 1, &[0x00213023]);
    let (at, write) = (1..=10)
        .find_map(|at| {
            let actions = cpu.on_event(at, SourceEvent::Wake);
            actions
                .iter()
                .find_map(submitted)
                .map(|request| (at, request))
        })
        .unwrap();
    assert!(matches!(write.operation, Operation::Write { .. }));
    assert_eq!(cpu.metrics.stores_committed, 1);
    cpu.on_admission(Tick(at), &write, TargetSend::Rejected);
    assert_eq!(cpu.metrics.store_writes_sent, 0);
    assert_eq!(cpu.buffered_writes(), (1, Some(write.id)));
    cpu.on_admission(Tick(at + 1), &write, TargetSend::Accepted);
    assert_eq!(cpu.metrics.store_writes_sent, 1);
    assert_eq!(cpu.metrics.store_writes_completed, 0);
    cpu.on_event(
        at + 2,
        SourceEvent::Response(Response {
            source: 0,
            id: write.id,
            result: ResponseResult::WriteAck,
        }),
    );
    assert_eq!(cpu.metrics.store_writes_completed, 1);
    assert_eq!(cpu.buffered_writes(), (0, None));
}

#[test]
fn buffered_store_releases_iq_before_forwarded_load_writes_back() {
    let config = OutOfOrderConfig {
        issue_queue_entries: NonZeroUsize::new(2).unwrap(),
        issue_width: NonZeroUsize::new(4).unwrap(),
        memory_units: NonZeroUsize::new(2).unwrap(),
        iew_to_commit_delay: 4,
        ..wide_config(4, 4)
    };
    let mut cpu = one_block(config, 1, &[0x00213023, 0x00013183, 0x00100213, 0x00200293]);
    cpu.on_event(1, SourceEvent::Wake);
    assert_eq!(cpu.metrics.load_forwarded, 1);
    assert_eq!(cpu.lsq.iq_occupancy(), 1);
    assert_eq!(cpu.lsq.len_stores(), 1);
    cpu.on_event(2, SourceEvent::Wake);
    assert_eq!(cpu.lsq.iq_occupancy(), 0);
    assert_eq!(cpu.lsq.len_loads(), 1);
    assert_eq!(cpu.lsq.len_stores(), 1);
    assert_eq!(cpu.metrics.committed, 0);
}

#[test]
fn ordered_store_fault_is_precise_and_wrong_path_store_never_sends() {
    for redirect in [false, true] {
        let config = OutOfOrderConfig {
            commit_to_iew_delay: 2,
            issue_to_execute_delay: 1,
            issue_width: NonZeroUsize::new(4).unwrap(),
            alu_latency: NonZeroUsize::new(4).unwrap(),
            ..wide_config(4, 4)
        };
        let first = if redirect { 0x00000863 } else { 0x13 };
        let mut cpu = one_block(config, 1, &[first, 0x00213023, 0x00300193, 0x13]);
        cpu.access = Some(Arc::new(PortAccess::default()));
        let mut writes = 0;
        for edge in 1..=24 {
            for action in cpu.on_event(edge, SourceEvent::Wake) {
                if let SourceAction::Send {
                    id,
                    operation: Operation::Write { .. },
                    ..
                } = action
                {
                    assert!(!redirect);
                    assert_eq!(cpu.metrics.committed, 1);
                    writes += 1;
                    cpu.on_event(
                        edge + 1,
                        SourceEvent::Response(Response {
                            source: 0,
                            id,
                            result: ResponseResult::Fault(TargetFault::Unmapped),
                        }),
                    );
                }
            }
        }
        assert_eq!(writes, usize::from(!redirect));
        assert_eq!(cpu.metrics.committed, 1);
        assert_eq!(cpu.arch.registers[3], 0);
        assert_eq!(
            cpu.arch.fault.as_ref().map(|fault| fault.pc),
            (!redirect).then_some(4)
        );
        if redirect {
            assert!(cpu.checkpoint_ready());
        }
    }
}

#[test]
fn data_fence_holds_younger_memory_but_allows_independent_compute() {
    let config = OutOfOrderConfig {
        commit_to_iew_delay: 3,
        issue_to_execute_delay: 1,
        issue_width: NonZeroUsize::new(4).unwrap(),
        ..wide_config(4, 4)
    };
    let mut cpu = one_block(config, 1, &[0x0ff0000f, 0x00013083, 0x00500193, 0x13]);
    for edge in 1..=8 {
        let actions = cpu.on_event(edge, SourceEvent::Wake);
        assert_eq!(
            actions.iter().any(|a| matches!(
                a,
                SourceAction::Send {
                    operation: Operation::Read { .. },
                    ..
                }
            )),
            edge == 8
        );
        if edge == 2 {
            assert_eq!(cpu.metrics.writebacks, 2);
        }
    }
    assert_eq!(cpu.metrics.fetched, 4);
    assert_eq!(cpu.metrics.committed, 1);
}

#[test]
fn memory_waits_count_once_per_busy_resource_and_cycle() {
    let four = NonZeroUsize::new(4).unwrap();
    for delay in [0, 1] {
        for (units, ports) in [(NonZeroUsize::MIN, four), (four, NonZeroUsize::MIN)] {
            let config = OutOfOrderConfig {
                issue_to_execute_delay: delay,
                issue_width: four,
                memory_units: units,
                cache_load_ports: ports,
                ..wide_config(4, 4)
            };
            let mut cpu = one_block(config, 1, &[0x00013083, 0x00813183, 0x01013203, 0x13]);
            for edge in 1..=4 {
                wake_and_accept(&mut cpu, edge);
                let wait_start = if units == four { delay as u64 } else { 0 };
                assert_eq!(cpu.metrics.fu_wait_events, (edge - wait_start).min(2));
                assert_eq!(cpu.metrics.loads_sent, (edge - delay as u64).min(3));
            }
        }
    }
}

#[test]
fn blocked_load_returns_its_unit_to_a_younger_store_on_the_same_edge() {
    let config = OutOfOrderConfig {
        issue_width: NonZeroUsize::new(4).unwrap(),
        memory_units: NonZeroUsize::new(2).unwrap(),
        cache_load_ports: NonZeroUsize::MIN,
        ..wide_config(4, 4)
    };
    let mut cpu = one_block(config, 1, &[0x00013083, 0x00813183, 0x00213823, 0x00213c23]);
    wake_and_accept(&mut cpu, 1);
    assert_eq!(cpu.metrics.issued, 2);
    assert_eq!(cpu.metrics.loads_sent, 1);
    assert!(cpu.lsq.store_has_data(2));
    assert_eq!(cpu.metrics.memory_unit_cycles, 2);
    assert_eq!(cpu.metrics.fu_wait_events, 2);
}

#[test]
fn ordered_address_detection_uses_a_memory_unit_with_zero_execute_delay() {
    let config = OutOfOrderConfig {
        commit_to_iew_delay: 2,
        issue_width: NonZeroUsize::new(4).unwrap(),
        memory_units: NonZeroUsize::MIN,
        ..wide_config(4, 4)
    };
    let mut cpu = one_block(config, 1, &[0x00213023; 4]);
    cpu.access = Some(Arc::new(PortAccess::default()));
    cpu.on_event(1, SourceEvent::Wake);
    assert_eq!(cpu.metrics.issued, 1);
    assert_eq!(cpu.metrics.memory_unit_cycles, 1);
}

#[test]
fn ordered_access_waits_for_commit_feedback_and_device_response() {
    for (word, load) in [(0x00013083, true), (0x00213023, false)] {
        for delay in [1, 4] {
            let config = OutOfOrderConfig {
                issue_to_execute_delay: 2,
                iew_to_commit_delay: 1,
                commit_to_iew_delay: delay,
                ..OutOfOrderConfig::minimal()
            };
            let mut cpu = one_block(config, 3, &[word]);
            cpu.access = Some(Arc::new(PortAccess::default()));
            let send = 3 + 1 + delay as u64 + 1 + if load { 2 } else { 0 };
            let mut sent = None;
            for edge in 1..=send + 2 {
                let actions = cpu.on_event(edge * 3, SourceEvent::Wake);
                for action in actions {
                    if let SourceAction::Send { id, operation, .. } = action {
                        assert_eq!(edge, send);
                        assert_eq!(matches!(operation, Operation::Read { .. }), load);
                        assert!(sent.replace(id).is_none());
                    }
                }
                assert_eq!(cpu.metrics.committed, 0);
                assert!(!cpu.checkpoint_ready());
            }
            let result = if load {
                ResponseResult::ReadData(41u64.to_le_bytes().to_vec().into())
            } else {
                ResponseResult::WriteAck
            };
            cpu.on_event(
                (send + 3) * 3,
                SourceEvent::Response(Response {
                    source: 0,
                    id: sent.unwrap(),
                    result,
                }),
            );
            for edge in send + 3..=send + 5 + delay as u64 {
                cpu.on_event(edge * 3, SourceEvent::Wake);
            }
            assert_eq!(cpu.metrics.committed, 1);
            assert_eq!(cpu.metrics.issued, if load { 2 } else { 1 });
            assert!(cpu.checkpoint_ready());
        }
    }
}

#[test]
fn fence_waits_for_dispatch_and_commit_feedback_before_execution() {
    for word in [0x0ff0000f, 0x0000100f] {
        let config = OutOfOrderConfig {
            rename_to_iew_delay: 2,
            issue_to_execute_delay: 1,
            commit_to_iew_delay: 3,
            ..OutOfOrderConfig::minimal()
        };
        let mut cpu = one_block(config, 1, &[word]);
        for edge in 1..=8 {
            let actions = cpu.on_event(edge, SourceEvent::Wake);
            assert_eq!(cpu.metrics.issued, u64::from(edge >= 7));
            assert_eq!(cpu.iq_used(), usize::from(edge < 7));
            assert_eq!(
                cpu.metrics.committed,
                u64::from(edge == 8 && word == 0x0ff0000f)
            );
            assert_eq!(
                actions
                    .iter()
                    .any(|a| matches!(a, SourceAction::SynchronizeInstructions { .. })),
                edge == 8 && word == 0x0000100f
            );
        }
    }
}

#[test]
fn atomic_issue_waits_for_commit_authorization_after_dispatch() {
    for delay in [1, 3] {
        for dispatch in [0, 2] {
            let config = OutOfOrderConfig {
                issue_to_execute_delay: 1,
                commit_to_iew_delay: delay,
                rename_to_iew_delay: dispatch,
                ..OutOfOrderConfig::minimal()
            };
            let mut cpu = one_block(config, 3, &[0x0001232f]);
            let issue = (1 + dispatch + delay + 1) as u64;
            for edge in 1..=issue + 1 {
                let actions = cpu.on_event(edge * 3, SourceEvent::Wake);
                assert_eq!(cpu.metrics.issued, u64::from(edge >= issue));
                assert_eq!(
                    actions
                        .iter()
                        .filter(|action| matches!(
                            action,
                            SourceAction::Send {
                                operation: Operation::Atomic { .. },
                                ..
                            }
                        ))
                        .count(),
                    usize::from(edge == issue + 1)
                );
                assert!(!cpu.checkpoint_ready());
            }
        }
    }
}

#[test]
fn atomic_holds_iq_while_waiting_for_rob_arrival_and_response() {
    let config = OutOfOrderConfig {
        rename_to_rob_delay: 2,
        ..OutOfOrderConfig::minimal()
    };
    let mut cpu = one_block(config, 1, &[0x0001232f]);
    for edge in 1..=2 {
        cpu.on_event(edge, SourceEvent::Wake);
        assert_eq!(cpu.metrics.issued, 0);
        assert_eq!(cpu.lsq.iq_occupancy(), 1);
    }
    let actions = cpu.on_event(3, SourceEvent::Wake);
    let id = actions
        .iter()
        .find_map(|action| match action {
            SourceAction::Send {
                id,
                operation: Operation::Atomic { .. },
                ..
            } => Some(*id),
            _ => None,
        })
        .unwrap();
    assert_eq!(cpu.lsq.iq_occupancy(), 1);
    cpu.on_event(
        4,
        SourceEvent::Response(Response {
            source: 0,
            id,
            result: ResponseResult::ReadData(41u32.to_le_bytes().to_vec().into()),
        }),
    );
    assert_eq!(cpu.lsq.iq_occupancy(), 1);
    cpu.on_event(4, SourceEvent::Wake);
    assert_eq!(cpu.lsq.iq_occupancy(), 0);
    assert_eq!(cpu.arch.registers[6], 41);
}
