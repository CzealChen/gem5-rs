mod memory_order;
mod op_classes;
mod prediction;
mod squash_pipeline;
mod timing;
mod traps;
use super::*;
use crate::clock::{CpuClock, Tick};
use crate::memory::{Fault as TargetFault, Response, ResponseResult};

fn submitted(action: &SourceAction) -> Option<crate::memory::Request> {
    let SourceAction::Send {
        id,
        address,
        operation,
        ..
    } = action
    else {
        return None;
    };
    Some(crate::memory::Request {
        source: 0,
        initiator: Some(0),
        id: *id,
        address: *address,
        operation: operation.clone(),
        priority: 0,
    })
}

fn wake_and_accept(cpu: &mut OutOfOrderCore, at: u64) -> Vec<SourceAction> {
    let actions = cpu.on_event(at, SourceEvent::Wake);
    for request in actions.iter().filter_map(submitted) {
        cpu.on_admission(Tick(at), &request, crate::memory::TargetSend::Accepted);
    }
    actions
}

fn drive(
    words: &[u32],
    observe: impl FnMut(&mut OutOfOrderCore),
) -> (OutOfOrderCore, Vec<(u64, u64, Operation)>) {
    drive_with_config(words, OutOfOrderConfig::minimal(), observe)
}

fn drive_with_config(
    words: &[u32],
    config: OutOfOrderConfig,
    observe: impl FnMut(&mut OutOfOrderCore),
) -> (OutOfOrderCore, Vec<(u64, u64, Operation)>) {
    drive_core(
        words,
        ArchState::new(0, 256).with_trace(true),
        config,
        observe,
    )
}

fn drive_core(
    words: &[u32],
    arch: ArchState,
    config: OutOfOrderConfig,
    mut observe: impl FnMut(&mut OutOfOrderCore),
) -> (OutOfOrderCore, Vec<(u64, u64, Operation)>) {
    let mut cpu = OutOfOrderCore::configured(arch, CpuClock::new(Tick(1)).unwrap(), config);
    cpu.instruction_access = Some(Arc::new(PortAccess::test_ram(0..(words.len() * 4) as u64)));
    let mut deliveries: BTreeMap<u64, Vec<Response>> = BTreeMap::new();
    let mut requests = Vec::new();
    for at in 0..4096 {
        for response in deliveries.remove(&at).unwrap_or_default() {
            cpu.on_event(at, SourceEvent::Response(response));
        }
        let actions = wake_and_accept(&mut cpu, at);
        observe(&mut cpu);
        for action in actions {
            match action {
                SourceAction::Send {
                    at: send_at,
                    id,
                    address,
                    operation,
                } => {
                    let (delay, result) = match &operation {
                        Operation::Fetch { size } => {
                            let start = (address.0 / 4) as usize;
                            let count = *size / 4;
                            let fetched = (0..count)
                                .map(|index| words.get(start + index))
                                .collect::<Option<Vec<_>>>();
                            let result = fetched.map_or(
                                ResponseResult::Fault(TargetFault::Unmapped),
                                |words| {
                                    let mut bytes = Vec::with_capacity(count * 4);
                                    for word in words {
                                        bytes.extend_from_slice(&word.to_le_bytes());
                                    }
                                    ResponseResult::ReadData(bytes.into())
                                },
                            );
                            (1, result)
                        }
                        Operation::Read { size } => {
                            let bytes = match size {
                                1 => vec![41],
                                2 => 41u16.to_le_bytes().to_vec(),
                                4 => 41u32.to_le_bytes().to_vec(),
                                8 => 41u64.to_le_bytes().to_vec(),
                                _ => panic!("unexpected read size {size}"),
                            };
                            (7, ResponseResult::ReadData(bytes.into()))
                        }
                        Operation::Write { .. } => (7, ResponseResult::WriteAck),
                        Operation::Atomic { width, .. } => {
                            let mut bytes = 41u64.to_le_bytes().to_vec();
                            bytes.truncate(width.bytes());
                            (7, ResponseResult::ReadData(bytes.into()))
                        }
                        other => panic!("unexpected operation {other:?}"),
                    };
                    requests.push((send_at, address.0, operation));
                    deliveries.entry(at + delay).or_default().push(Response {
                        source: 0,
                        id,
                        result,
                    });
                }
                SourceAction::SynchronizeInstructions { id } => {
                    deliveries.entry(at + 1).or_default().push(Response {
                        source: 0,
                        id,
                        result: ResponseResult::WriteAck,
                    });
                }
                SourceAction::Stop(_) | SourceAction::Exit(_) => return (cpu, requests),
                SourceAction::WithdrawIfPending { id } | SourceAction::WithdrawAt { id, .. } => {
                    assert!(
                        deliveries
                            .values()
                            .flatten()
                            .any(|response| response.id == id)
                    );
                }
                SourceAction::WakeAt(_) | SourceAction::ClearReservation => (),
                other => panic!("unexpected action {other:?}"),
            }
        }
    }
    panic!("missing terminal fault");
}

#[test]
fn independent_alu_executes_while_an_older_load_waits() {
    let mut out_of_order = false;
    let (cpu, _) = drive(&[0x00013083, 0x00500193, 0x00308233, 0], |cpu| {
        if !cpu.data_requests.is_empty() && cpu.rob.get(&1).is_some_and(|entry| entry.ready()) {
            out_of_order = true;
        }
    });
    assert!(out_of_order);
    assert_eq!(cpu.arch.registers[1], 41);
    assert_eq!(cpu.arch.registers[3], 5);
    assert_eq!(cpu.arch.registers[4], 46);
    assert_eq!(
        cpu.arch.commits.iter().map(|c| c.pc).collect::<Vec<_>>(),
        [0, 4, 8]
    );
    assert_eq!(cpu.arch.fault.as_ref().unwrap().pc, 12);
}

#[test]
fn mispredicted_branch_squashes_younger_instructions_and_refetches_target() {
    let (cpu, _) = drive(&[0x00000463, 0x00900293, 0x00300313, 0], |_| {});
    assert_eq!(cpu.metrics.branch_redirects, 1);
    assert_eq!(cpu.arch.registers[5], 0);
    assert_eq!(cpu.arch.registers[6], 3);
    assert_eq!(
        cpu.arch.commits.iter().map(|c| c.pc).collect::<Vec<_>>(),
        [0, 8]
    );
    assert_eq!(cpu.arch.fault.as_ref().unwrap().pc, 12);
}

#[test]
fn restored_store_cannot_wait_for_its_own_reused_sequence() {
    let config = OutOfOrderConfig {
        store_set_clear_period: NonZeroUsize::MIN,
        fetch_width: NonZeroUsize::new(4).unwrap(),
        fetch_depth: NonZeroUsize::new(4).unwrap(),
        ..OutOfOrderConfig::minimal()
    };
    let make = || {
        OutOfOrderCore::configured(
            ArchState::new(0, 256),
            CpuClock::new(Tick(1)).unwrap(),
            config,
        )
    };
    let mut cpu = make();
    cpu.mem_dep.violation(12, 16, 1);
    for seq in [1, 3] {
        cpu.mem_dep.dispatch(12, seq, MemoryKind::Store);
        cpu.mem_dep.issued_store(seq);
        cpu.mem_dep.retire(seq);
    }
    cpu.mem_dep.violation(12, 16, 2);
    let saved = cpu.save_cpu().unwrap();
    let mut restored = make();
    restored.restore_cpu(saved).unwrap();
    let actions = restored.on_event(0, SourceEvent::Wake);
    let SourceAction::Send { id, .. } = actions[0] else {
        panic!()
    };
    let bytes = [0x13_u32, 0x13, 0x13, 0x00213023]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect::<Vec<_>>();
    restored.pause_fetch(true);
    restored.on_event(
        1,
        SourceEvent::Response(Response {
            source: 0,
            id,
            result: ResponseResult::ReadData(bytes.into()),
        }),
    );
    for at in 1..=16 {
        restored.on_event(at, SourceEvent::Wake);
    }
    assert_eq!(restored.metrics.dispatched, 4);
    assert_eq!(restored.metrics.committed, 4);
    assert_eq!(restored.metrics.store_set_wait_events, 0);
}

#[test]
fn checkpoint_rejects_mismatched_predictor_tables() {
    let make = |config| {
        OutOfOrderCore::configured(
            ArchState::new(0, 256),
            CpuClock::new(Tick(1)).unwrap(),
            config,
        )
    };
    let config = OutOfOrderConfig::default();
    let mut cpu = make(config);
    let original = cpu.save_cpu().unwrap();
    let mut live = original.clone();
    live["store_set"]["pending"] = serde_json::json!({"3": 0});
    assert!(cpu.restore_cpu(live).is_err());
    let mut legacy = original.clone();
    legacy["store_set"]["lfst"][0] = serde_json::json!(3);
    cpu.restore_cpu(legacy).unwrap();
    assert_eq!(cpu.save_cpu().unwrap(), original);
    for key in ["ssit", "lfst", "ssit_replacement"] {
        let mut broken = original.clone();
        broken["store_set"][key] = serde_json::json!([]);
        assert!(cpu.restore_cpu(broken).is_err());
    }
    let mut saved = original.clone();
    let other = make(OutOfOrderConfig {
        direction_entries: config.direction_entries / 2,
        ..config
    });
    saved["predictor"] = other.save_cpu().unwrap()["predictor"].clone();
    assert!(cpu.restore_cpu(saved).is_err());
    assert_eq!(cpu.save_cpu().unwrap(), original);
}

#[test]
fn equal_target_branches_repair_history_before_younger_predictions() {
    for (word, taken) in [(0x00001263, false), (0x00000263, true)] {
        let config = OutOfOrderConfig {
            direction_entries: 8,
            history_bits: 2,
            ..OutOfOrderConfig::minimal()
        };
        let mut saved = false;
        let mut younger = None;
        let (cpu, _) = drive_with_config(&[word, 0x00001263, 0], config, |cpu| {
            if cpu.last_event == Some(0) {
                let predicted = cpu.predictor.lookup_decoded(0, &Decoded::new(word));
                assert!(!predicted.taken);
                assert_eq!(predicted.next, 4);
                cpu.pause_fetch(true);
            }
            if !saved && cpu.metrics.committed == 1 {
                assert_eq!(cpu.arch.pc, 4);
                assert_eq!(cpu.committed_history, u64::from(taken));
                assert_eq!(cpu.predictor.history_value(), cpu.committed_history);
                cpu.save_cpu().unwrap();
                saved = true;
                cpu.pause_fetch(false);
            }
            if let Some(entry) = cpu.rob.values().find(|e| e.pc == 4) {
                younger = Some(cpu.predictor.history_at(entry.fetch_history));
            }
        });
        assert!(saved);
        assert_eq!(younger, Some(u64::from(taken)));
        assert_eq!(cpu.committed_history, u64::from(taken) << 1);
        assert_eq!(cpu.predictor.history_value(), cpu.committed_history);
    }
}

#[test]
fn external_interrupt_makes_progress_in_a_busy_window() {
    for (enabled, withdraw, latency) in [
        (false, false, 0),
        (true, true, 0),
        (true, false, 0),
        (true, true, 3),
        (true, false, 3),
    ] {
        let line = std::rc::Rc::new(std::cell::Cell::new(false));
        let mut arch = ArchState::new(0, 256).with_trace(true).with_budget(96);
        arch.machine = Some(crate::machine::Machine::default());
        arch.machine_external = Some(line.clone());
        let enable = if enabled { 0x30046073 } else { 0x13 };
        let words = [
            0x02000093, 0x30509073, 0x80000093, 0x30409073, enable, 0x0000006f, 0x13, 0x13,
            0x00118193, 0x30200073,
        ];
        let config = OutOfOrderConfig {
            btb_entries: 16,
            trap_latency: latency,
            alu_latency: NonZeroUsize::new(4).unwrap(),
            ..OutOfOrderConfig::minimal()
        };
        let mut raised = None;
        let mut vector = None;
        let mut busy = 0;
        let (cpu, _) = drive_core(&words, arch, config, |cpu| {
            let at = cpu.last_event.unwrap();
            let state = cpu.arch.machine.as_ref().unwrap().snapshot();
            if raised.is_none() && cpu.arch.committed >= 24 {
                assert!(cpu.predictor.lookup(20).hit);
                assert!(cpu.rob.len() >= 3);
                assert_ne!(state.mie & 2048, 0);
                assert_eq!(state.mstatus & 8 != 0, enabled);
                raised = Some(at);
                line.set(true);
            } else if let Some(start) = raised {
                if withdraw && ((latency == 0 && at == start + 1) || cpu.trap_ready_at.is_some()) {
                    line.set(false);
                }
                if line.get() && !cpu.rob.is_empty() {
                    busy += 1;
                }
                if cpu.arch.pc == 32 && vector.is_none() {
                    assert_eq!(state.mcause, (1 << 63) | 11);
                    assert_eq!(state.mepc, 20);
                    vector = Some(at);
                    line.set(false);
                }
            }
        });
        assert!(busy > 0 || withdraw);
        if latency > 0 {
            assert_eq!(
                cpu.metrics.trap_wait_cycles,
                if withdraw { 1 } else { latency as u64 }
            );
        }
        let expected = enabled && !withdraw;
        assert_eq!(cpu.arch.registers[3], u64::from(expected));
        assert_eq!(vector.is_some(), expected);
        if let Some(at) = vector {
            assert!(at - raised.unwrap() <= config.rob_entries.get() as u64 + 4);
            assert!(
                cpu.arch
                    .commits
                    .windows(3)
                    .any(|c| c[0].pc == 32 && c[1].pc == 36 && c[2].pc == 20)
            );
        }
        assert!(cpu.last_event.unwrap() < 96 * 5);
    }
}

#[test]
fn branch_history_survives_mispredict_rollback() {
    let config = OutOfOrderConfig {
        direction_entries: 16,
        history_bits: 4,
        ..OutOfOrderConfig::minimal()
    };
    let (cpu, _) = drive_with_config(&[0x00000463, 0x00900293, 0x00300313, 0], config, |_| {});
    assert_eq!(cpu.predictor.history_value(), 1);
    assert_eq!(cpu.committed_history, 1);
}

#[test]
fn dependent_branch_resolution_squashes_already_dispatched_younger_instructions() {
    let (cpu, _) = drive(&[0x00013083, 0x00009463, 0x00900293, 0x00300293, 0], |_| {});
    assert_eq!(cpu.arch.registers[5], 3);
    assert_eq!(
        cpu.arch.commits.iter().map(|c| c.pc).collect::<Vec<_>>(),
        [0, 4, 12]
    );
    assert_eq!(cpu.arch.fault.as_ref().unwrap().pc, 16);
}

#[test]
fn squashing_serializing_younger_instruction_resumes_fetch() {
    let (cpu, _) = drive(&[0x00013083, 0x00009463, 0x0000100f, 0x00300293, 0], |_| {});
    assert!(!cpu.serial_pending);
    assert_eq!(
        cpu.arch.commits.iter().map(|c| c.pc).collect::<Vec<_>>(),
        [0, 4, 12]
    );
    assert_eq!(cpu.timing.instruction_syncs, 0);
    assert_eq!(cpu.arch.fault.as_ref().unwrap().pc, 16);
}

#[test]
fn store_releases_only_after_write_acknowledgement() {
    let (cpu, requests) = drive(&[0x00700293, 0x00512023, 0], |_| {});
    assert!(requests.iter().any(|(_, address, operation)| {
        *address == 256 && matches!(operation, Operation::Write { data } if data == &[7, 0, 0, 0])
    }));
    assert_eq!(
        cpu.arch.commits.iter().map(|c| c.pc).collect::<Vec<_>>(),
        [0, 4]
    );
    assert_eq!(cpu.arch.fault.as_ref().unwrap().pc, 8);
}

#[test]
fn fence_i_invalidates_branch_targets_before_refetch() {
    let config = OutOfOrderConfig {
        btb_entries: 8,
        ..OutOfOrderConfig::minimal()
    };
    let mut trained = false;
    let (cpu, _) = drive_with_config(&[0x0080006f, 0, 0x0000100f, 0], config, |cpu| {
        if cpu.pending_sync.is_some() {
            let prediction = cpu.predictor.lookup(0);
            trained = prediction.hit && prediction.next == 8;
        }
    });
    assert!(trained);
    assert_eq!(cpu.timing.instruction_sync_completed, 1);
    assert!(!cpu.predictor.lookup(0).hit);
}

#[test]
fn fence_i_waits_for_instruction_sync_before_retiring() {
    let (cpu, _) = drive(&[0x0000100f, 0x00700293, 0], |_| {});
    assert_eq!(
        cpu.arch.commits.iter().map(|c| c.pc).collect::<Vec<_>>(),
        [0, 4]
    );
    assert_eq!(cpu.timing.instruction_syncs, 1);
    assert_eq!(cpu.timing.instruction_sync_completed, 1);
    assert_eq!(cpu.arch.registers[5], 7);
    assert_eq!(cpu.arch.fault.as_ref().unwrap().pc, 8);
}

#[test]
fn fetch_and_dispatch_width_issue_multiple_instructions_per_cycle() {
    let config = OutOfOrderConfig {
        fetch_width: NonZeroUsize::new(2).unwrap(),
        fetch_depth: NonZeroUsize::new(8).unwrap(),
        dispatch_width: NonZeroUsize::new(2).unwrap(),
        ..OutOfOrderConfig::minimal()
    };
    let (cpu, requests) =
        drive_with_config(&[0x00108093, 0x00108093, 0x00108093, 0], config, |_| {});
    assert!(
        requests.iter().any(|(_, _, operation)| {
            matches!(operation, Operation::Fetch { size } if *size > 4)
        })
    );
    assert_eq!(cpu.arch.registers[1], 3);
    assert_eq!(
        cpu.arch.commits.iter().map(|c| c.pc).collect::<Vec<_>>(),
        [0, 4, 8]
    );
    assert_eq!(cpu.arch.fault.as_ref().unwrap().pc, 12);
}

#[test]
fn writeback_width_limits_ready_results() {
    let config = OutOfOrderConfig {
        fetch_width: NonZeroUsize::new(4).unwrap(),
        fetch_depth: NonZeroUsize::new(16).unwrap(),
        decode_width: NonZeroUsize::new(4).unwrap(),
        rename_width: NonZeroUsize::new(4).unwrap(),
        dispatch_width: NonZeroUsize::new(4).unwrap(),
        issue_width: NonZeroUsize::new(4).unwrap(),
        commit_width: NonZeroUsize::new(4).unwrap(),
        wb_width: NonZeroUsize::new(1).unwrap(),
        alu_units: NonZeroUsize::new(4).unwrap(),
        alu_latency: NonZeroUsize::new(2).unwrap(),
        ..OutOfOrderConfig::minimal()
    };
    let (cpu, _) = drive_with_config(
        &[0x00100093, 0x00200113, 0x00300193, 0x00400213, 0],
        config,
        |_| {},
    );
    assert_eq!(cpu.arch.registers[1], 1);
    assert_eq!(cpu.arch.registers[2], 2);
    assert_eq!(cpu.arch.registers[3], 3);
    assert_eq!(cpu.arch.registers[4], 4);
    assert!(cpu.metrics.writeback_stalled_cycles > 0);
    assert_eq!(
        cpu.arch.commits.iter().map(|c| c.pc).collect::<Vec<_>>(),
        [0, 4, 8, 12]
    );
    assert_eq!(cpu.arch.fault.as_ref().unwrap().pc, 16);
}

#[test]
fn forwarded_load_leaves_the_cache_port_for_an_independent_read() {
    for (units, overlap) in [(3, true), (2, false)] {
        let config = OutOfOrderConfig {
            fetch_width: NonZeroUsize::new(4).unwrap(),
            fetch_depth: NonZeroUsize::new(8).unwrap(),
            decode_width: NonZeroUsize::new(4).unwrap(),
            rename_width: NonZeroUsize::new(4).unwrap(),
            dispatch_width: NonZeroUsize::new(4).unwrap(),
            issue_width: NonZeroUsize::new(4).unwrap(),
            memory_units: NonZeroUsize::new(units).unwrap(),
            cache_load_ports: NonZeroUsize::MIN,
            ..OutOfOrderConfig::minimal()
        };
        let mut forwarded = None;
        let (cpu, requests) =
            drive_with_config(&[0x00013023, 0x00013183, 0x00813203, 0], config, |cpu| {
                if cpu.metrics.load_forwarded == 1 && forwarded.is_none() {
                    forwarded = cpu.last_event;
                }
            });
        let reads: Vec<_> = requests
            .iter()
            .filter(|(_, _, op)| matches!(op, Operation::Read { .. }))
            .collect();
        assert_eq!(reads.len(), 1);
        assert_eq!(reads[0].1, 264);
        assert_eq!(reads[0].0, forwarded.unwrap() + u64::from(!overlap));
        assert_eq!((cpu.arch.registers[3], cpu.arch.registers[4]), (0, 41));
        assert_eq!(cpu.metrics.loads_sent, 1);
        assert_eq!(cpu.metrics.load_forwarded, 1);
    }
}

#[test]
fn cache_load_ports_limit_concurrent_loads() {
    let config = OutOfOrderConfig {
        fetch_width: NonZeroUsize::new(4).unwrap(),
        fetch_depth: NonZeroUsize::new(16).unwrap(),
        decode_width: NonZeroUsize::new(4).unwrap(),
        rename_width: NonZeroUsize::new(4).unwrap(),
        dispatch_width: NonZeroUsize::new(4).unwrap(),
        issue_width: NonZeroUsize::new(4).unwrap(),
        commit_width: NonZeroUsize::new(4).unwrap(),
        memory_units: NonZeroUsize::new(4).unwrap(),
        cache_load_ports: NonZeroUsize::new(1).unwrap(),
        ..OutOfOrderConfig::minimal()
    };
    let (cpu, _) = drive_with_config(&[0x00013083, 0x00813183, 0x00308233, 0], config, |_| {});
    assert!(cpu.metrics.fu_wait_events > 0);
    assert_eq!(cpu.arch.registers[1], 41);
    assert_eq!(cpu.arch.registers[3], 41);
    assert_eq!(cpu.arch.registers[4], 82);
    assert_eq!(
        cpu.arch.commits.iter().map(|c| c.pc).collect::<Vec<_>>(),
        [0, 4, 8]
    );
    assert_eq!(cpu.arch.fault.as_ref().unwrap().pc, 12);
}

#[test]
fn cache_store_ports_limit_writeback_not_store_execution() {
    let config = OutOfOrderConfig {
        fetch_width: NonZeroUsize::new(4).unwrap(),
        fetch_depth: NonZeroUsize::new(16).unwrap(),
        decode_width: NonZeroUsize::new(4).unwrap(),
        rename_width: NonZeroUsize::new(4).unwrap(),
        dispatch_width: NonZeroUsize::new(4).unwrap(),
        issue_width: NonZeroUsize::new(4).unwrap(),
        commit_width: NonZeroUsize::new(4).unwrap(),
        memory_units: NonZeroUsize::new(4).unwrap(),
        cache_store_ports: NonZeroUsize::new(1).unwrap(),
        ..OutOfOrderConfig::minimal()
    };
    let (cpu, requests) = drive_with_config(
        &[
            0x00700293, 0x00900313, 0x00512023, 0x00612423, 0x0330000f, 0, 0, 0,
        ],
        config,
        |_| {},
    );
    assert_eq!(cpu.metrics.fu_wait_events, 0);
    let writes: Vec<_> = requests
        .iter()
        .filter_map(|(at, _, op)| matches!(op, Operation::Write { .. }).then_some(*at))
        .collect();
    assert_eq!(writes.len(), 2);
    assert_eq!(writes[1], writes[0] + 1);
    assert!(requests.iter().any(|(_, address, operation)| {
        *address == 256 && matches!(operation, Operation::Write { data } if data == &[7, 0, 0, 0])
    }));
    assert_eq!(cpu.arch.registers[5], 7);
    assert_eq!(cpu.arch.registers[6], 9);
    assert_eq!(
        cpu.arch.commits.iter().map(|c| c.pc).collect::<Vec<_>>(),
        [0, 4, 8, 12, 16]
    );
    assert_eq!(cpu.arch.fault.as_ref().unwrap().pc, 20);
}

#[test]
fn nonpipelined_alu_serializes_issue() {
    let config = OutOfOrderConfig {
        fetch_width: NonZeroUsize::new(4).unwrap(),
        fetch_depth: NonZeroUsize::new(16).unwrap(),
        decode_width: NonZeroUsize::new(4).unwrap(),
        rename_width: NonZeroUsize::new(4).unwrap(),
        dispatch_width: NonZeroUsize::new(4).unwrap(),
        issue_width: NonZeroUsize::new(4).unwrap(),
        commit_width: NonZeroUsize::new(4).unwrap(),
        alu_units: NonZeroUsize::new(1).unwrap(),
        alu_latency: NonZeroUsize::new(2).unwrap(),
        alu_pipelined: false,
        ..OutOfOrderConfig::minimal()
    };
    let (cpu, _) = drive_with_config(&[0x00100093, 0x00200113, 0x00300193, 0], config, |_| {});
    assert!(cpu.metrics.fu_wait_events > 0);
    assert_eq!(cpu.arch.registers[1], 1);
    assert_eq!(cpu.arch.registers[2], 2);
    assert_eq!(cpu.arch.registers[3], 3);
    assert_eq!(
        cpu.arch.commits.iter().map(|c| c.pc).collect::<Vec<_>>(),
        [0, 4, 8]
    );
    assert_eq!(cpu.arch.fault.as_ref().unwrap().pc, 12);
}

#[test]
fn multiply_and_divide_latencies_preserve_results() {
    let config = OutOfOrderConfig {
        fetch_width: NonZeroUsize::new(4).unwrap(),
        fetch_depth: NonZeroUsize::new(16).unwrap(),
        decode_width: NonZeroUsize::new(4).unwrap(),
        rename_width: NonZeroUsize::new(4).unwrap(),
        dispatch_width: NonZeroUsize::new(4).unwrap(),
        issue_width: NonZeroUsize::new(4).unwrap(),
        commit_width: NonZeroUsize::new(4).unwrap(),
        multiply_divide_units: NonZeroUsize::new(1).unwrap(),
        multiply_latency: NonZeroUsize::new(3).unwrap(),
        divide_latency: NonZeroUsize::new(20).unwrap(),
        ..OutOfOrderConfig::minimal()
    };
    let (cpu, _) = drive_with_config(
        &[
            0x02a00093, 0x00600113, 0x022081b3, 0x0220c233, 0x004182b3, 0, 0, 0, 0, 0, 0,
        ],
        config,
        |_| {},
    );
    assert_eq!(cpu.arch.registers[3], 252);
    assert_eq!(cpu.arch.registers[4], 7);
    assert_eq!(cpu.arch.registers[5], 259);
    assert_eq!(
        cpu.arch.commits.iter().map(|c| c.pc).collect::<Vec<_>>(),
        [0, 4, 8, 12, 16]
    );
    assert_eq!(cpu.arch.fault.as_ref().unwrap().pc, 20);
}

#[test]
fn configuration_rejects_invalid_resource_sizes() {
    let mut config = OutOfOrderConfig::minimal();
    assert!(config.validate(1).is_ok());
    config.physical_registers = NonZeroUsize::new(32).unwrap();
    assert!(config.validate(1).is_err());
    let mut config = OutOfOrderConfig {
        history_bits: 4,
        direction_entries: 0,
        ..Default::default()
    };
    assert!(config.validate(1).is_err());
    config.direction_entries = 16;
    assert!(config.validate(1).is_ok());
    let mut config = OutOfOrderConfig {
        lfst_entries: NonZeroUsize::new(3).unwrap(),
        ..Default::default()
    };
    assert!(config.validate(1).is_err());
    config.lfst_entries = NonZeroUsize::new(1024).unwrap();
    config.ssit_assoc = NonZeroUsize::new(3).unwrap();
    assert!(config.validate(1).is_err());
    let mut zero_load_queue = serde_json::to_value(OutOfOrderConfig::minimal()).unwrap();
    zero_load_queue["load_queue_entries"] = serde_json::json!(0);
    assert!(serde_json::from_value::<OutOfOrderConfig>(zero_load_queue).is_err());
    let mut zero_store_queue = serde_json::to_value(OutOfOrderConfig::minimal()).unwrap();
    zero_store_queue["store_queue_entries"] = serde_json::json!(0);
    assert!(serde_json::from_value::<OutOfOrderConfig>(zero_store_queue).is_err());
    let small_fetch_buffer = OutOfOrderConfig {
        fetch_buffer_bytes: NonZeroUsize::new(3).unwrap(),
        ..OutOfOrderConfig::minimal()
    };
    assert!(small_fetch_buffer.validate(1).is_err());
}

#[test]
fn multiple_loads_issue_before_earlier_responses_return() {
    let mut overlapped = false;
    let (cpu, _) = drive(&[0x00013083, 0x00813183, 0x00308233, 0], |cpu| {
        if cpu.data_requests.len() >= 2 {
            overlapped = true;
        }
    });
    assert!(overlapped);
    assert!(cpu.metrics.cycles > 0);
    assert!(cpu.metrics.loads_sent >= 2);
    assert_eq!(
        cpu.metrics.rob_occupancy.iter().sum::<u64>(),
        cpu.metrics.cycles
    );
    assert_eq!(cpu.arch.registers[1], 41);
    assert_eq!(cpu.arch.registers[3], 41);
    assert_eq!(cpu.arch.registers[4], 82);
    assert_eq!(
        cpu.arch.commits.iter().map(|c| c.pc).collect::<Vec<_>>(),
        [0, 4, 8]
    );
    assert_eq!(cpu.arch.fault.as_ref().unwrap().pc, 12);
}

#[test]
fn younger_load_forwards_from_retired_store_buffer() {
    let (cpu, requests) = drive(&[0x00700293, 0x00512023, 0x00012303, 0], |_| {});
    assert!(
        requests
            .iter()
            .any(|(_, address, operation)| *address == 256
                && matches!(operation, Operation::Write { data } if data == &[7, 0, 0, 0]))
    );
    assert!(
        !requests
            .iter()
            .any(|(_, _, operation)| matches!(operation, Operation::Read { .. }))
    );
    assert_eq!(cpu.metrics.load_forwarded, 1);
    assert_eq!(cpu.metrics.stores_committed, 1);
    assert!(cpu.metrics.store_writes_sent >= 1);
    assert_eq!(cpu.arch.registers[6], 7);
    assert_eq!(
        cpu.arch.commits.iter().map(|c| c.pc).collect::<Vec<_>>(),
        [0, 4, 8]
    );
    assert_eq!(cpu.arch.fault.as_ref().unwrap().pc, 12);
}

#[test]
fn younger_load_bypasses_nonoverlapping_uncommitted_store() {
    let mut bypassed = false;
    let (cpu, _) = drive(
        &[0x00002283, 0x00700313, 0x10602023, 0x20002383, 0],
        |cpu| {
            if cpu.lsq.store_has_data(2) && cpu.data_requests.transferring(3) {
                bypassed = true;
            }
        },
    );
    assert!(bypassed);
    assert_eq!(cpu.arch.registers[7], 41);
    assert_eq!(
        cpu.arch.commits.iter().map(|c| c.pc).collect::<Vec<_>>(),
        [0, 4, 8, 12]
    );
    assert_eq!(cpu.arch.fault.as_ref().unwrap().pc, 16);
}

#[test]
fn younger_load_forwards_from_uncommitted_store() {
    let mut forwarded_early = false;
    let (cpu, requests) = drive(
        &[0x00002283, 0x00700313, 0x10602023, 0x10002383, 0],
        |cpu| {
            if cpu.lsq.store_has_data(2) && cpu.rob.get(&3).is_some_and(|entry| entry.ready()) {
                forwarded_early = true;
            }
        },
    );
    assert!(forwarded_early);
    assert!(
        !requests
            .iter()
            .any(|(_, address, operation)| *address == 256
                && matches!(operation, Operation::Read { .. }))
    );
    assert_eq!(cpu.metrics.load_forwarded, 1);
    assert_eq!(cpu.arch.registers[7], 7);
    assert_eq!(
        cpu.arch.commits.iter().map(|c| c.pc).collect::<Vec<_>>(),
        [0, 4, 8, 12]
    );
    assert_eq!(cpu.arch.fault.as_ref().unwrap().pc, 16);
}

#[test]
fn younger_load_reading_past_unknown_store_replays_after_store_resolves() {
    let mut speculated = false;
    let (cpu, _) = drive(
        &[
            0x00002283, 0x0d728293, 0x00700313, 0x0062a023, 0x10002383, 0,
        ],
        |cpu| {
            if !cpu.lsq.store_has_data(3) && cpu.lsq.load_access(4).is_some() {
                speculated = true;
            }
        },
    );
    assert!(speculated);
    assert_eq!(cpu.metrics.memory_order_violations, 1);
    assert_eq!(cpu.arch.registers[7], 7);
    assert_eq!(
        cpu.arch.commits.iter().map(|c| c.pc).collect::<Vec<_>>(),
        [0, 4, 8, 12, 16]
    );
    assert_eq!(cpu.arch.fault.as_ref().unwrap().pc, 20);
}

#[test]
fn atomic_dispatch_counts_toward_store_set_expiration() {
    for (middle, violations) in [(0x13, 1), (0x0001202f, 2)] {
        let config = OutOfOrderConfig {
            store_set_clear_period: NonZeroUsize::new(2).unwrap(),
            ..OutOfOrderConfig::minimal()
        };
        let (cpu, _) = drive_with_config(
            &[
                0x00200493, 0x00700313, 0x00002283, 0x0d728293, 0x0062a023, 0x10002383, middle,
                0xfff48493, 0xfe0494e3, 0,
            ],
            config,
            |_| {},
        );
        assert_eq!(cpu.arch.registers[7], 7);
        assert_eq!(cpu.arch.registers[9], 0);
        assert_eq!(cpu.metrics.memory_order_violations, violations);
    }
}

#[test]
fn store_set_prediction_avoids_repeated_load_violation() {
    let (cpu, _) = drive(
        &[
            0x00200493, 0x00700313, 0x00002283, 0x0d728293, 0x0062a023, 0x10002383, 0xfff48493,
            0xfe0496e3, 0,
        ],
        |_| {},
    );
    assert_eq!(cpu.arch.registers[7], 7);
    assert_eq!(cpu.arch.registers[9], 0);
    assert_eq!(cpu.metrics.memory_order_violations, 1);
    assert!(cpu.metrics.store_set_predictions > 0);
    assert!(cpu.metrics.store_set_wait_events > 0);
    assert_eq!(cpu.arch.fault.as_ref().unwrap().pc, 32);
}

#[test]
fn completed_speculative_load_replays_after_older_store_resolves() {
    let mut speculated = false;
    let (cpu, _) = drive(
        &[
            0x00002283, 0x0d728293, 0x0002a283, 0x00700313, 0x0d728293, 0x0062a023, 0x10002383, 0,
        ],
        |cpu| {
            if !cpu.lsq.store_has_data(5) && cpu.lsq.load_access(6).is_some() {
                speculated = true;
            }
        },
    );
    assert!(speculated);
    assert_eq!(cpu.metrics.memory_order_violations, 1);
    assert_eq!(cpu.arch.registers[7], 7);
    assert_eq!(
        cpu.arch.commits.iter().map(|c| c.pc).collect::<Vec<_>>(),
        [0, 4, 8, 12, 16, 20, 24]
    );
    assert_eq!(cpu.arch.fault.as_ref().unwrap().pc, 28);
}

#[test]
fn squashed_speculative_load_response_is_ignored() {
    let (cpu, requests) = drive(&[0x00013083, 0x00009463, 0x00012283, 0x00300313, 0], |_| {});
    assert!(requests.iter().any(|(_, address, operation)| {
        *address == 256 && matches!(operation, Operation::Read { .. })
    }));
    assert_eq!(cpu.metrics.loads_cancelled, 1);
    assert_eq!(
        cpu.metrics.loads_sent,
        cpu.metrics.loads_completed + cpu.metrics.loads_cancelled
    );
    assert_eq!(cpu.metrics.committed, 3);
    assert_eq!(cpu.arch.registers[5], 0);
    assert_eq!(cpu.arch.registers[6], 3);
    assert_eq!(
        cpu.arch.commits.iter().map(|c| c.pc).collect::<Vec<_>>(),
        [0, 4, 12]
    );
    assert_eq!(cpu.arch.fault.as_ref().unwrap().pc, 16);
}

#[test]
fn load_queue_capacity_stalls_dispatch_until_commit() {
    let config = OutOfOrderConfig {
        fetch_width: NonZeroUsize::new(4).unwrap(),
        fetch_depth: NonZeroUsize::new(16).unwrap(),
        decode_width: NonZeroUsize::new(4).unwrap(),
        rename_width: NonZeroUsize::new(4).unwrap(),
        dispatch_width: NonZeroUsize::new(4).unwrap(),
        issue_width: NonZeroUsize::new(4).unwrap(),
        commit_width: NonZeroUsize::new(4).unwrap(),
        load_queue_entries: NonZeroUsize::new(1).unwrap(),
        ..OutOfOrderConfig::minimal()
    };
    let (cpu, _) = drive_with_config(&[0x00013083, 0x00813183, 0, 0], config, |_| {});
    assert!(cpu.metrics.load_queue_full_cycles > 0);
    assert_eq!(
        cpu.metrics.load_queue_occupancy.iter().sum::<u64>(),
        cpu.metrics.cycles
    );
    assert_eq!(cpu.arch.registers[1], 41);
    assert_eq!(cpu.arch.registers[3], 41);
    assert_eq!(
        cpu.arch.commits.iter().map(|c| c.pc).collect::<Vec<_>>(),
        [0, 4]
    );
    assert_eq!(cpu.arch.fault.as_ref().unwrap().pc, 8);
    assert!(cpu.lsq.is_empty());
}

#[test]
fn store_queue_capacity_is_held_until_write_ack() {
    let config = OutOfOrderConfig {
        fetch_width: NonZeroUsize::new(4).unwrap(),
        fetch_depth: NonZeroUsize::new(16).unwrap(),
        decode_width: NonZeroUsize::new(4).unwrap(),
        rename_width: NonZeroUsize::new(4).unwrap(),
        dispatch_width: NonZeroUsize::new(4).unwrap(),
        issue_width: NonZeroUsize::new(4).unwrap(),
        commit_width: NonZeroUsize::new(4).unwrap(),
        store_queue_entries: NonZeroUsize::new(1).unwrap(),
        ..OutOfOrderConfig::minimal()
    };
    let mut held = false;
    let (cpu, requests) = drive_with_config(
        &[0x00700293, 0x00900313, 0x00512023, 0x00612423, 0],
        config,
        |cpu| {
            let occupied =
                cpu.stores.len() + cpu.lsq.len_stores() + cpu.queued_memory(MemoryKind::Store);
            assert!(
                occupied <= 1,
                "single SQ entry reused before acknowledgment"
            );
            held |= cpu.stores.len() == 1 && cpu.metrics.store_queue_full_cycles > 0;
        },
    );
    assert!(held);
    assert_eq!(cpu.metrics.store_writes_completed, 1);
    assert!(cpu.metrics.store_queue_full_cycles > 0);
    assert_eq!(
        cpu.metrics.store_queue_occupancy.iter().sum::<u64>(),
        cpu.metrics.cycles
    );
    assert_eq!(cpu.metrics.stores_committed, 2);
    assert!(requests.iter().any(|(_, address, operation)| {
        *address == 256 && matches!(operation, Operation::Write { data } if data == &[7, 0, 0, 0])
    }));
    assert_eq!(cpu.stores.byte(264, None), Some(9));
    assert_eq!(
        cpu.arch.commits.iter().map(|c| c.pc).collect::<Vec<_>>(),
        [0, 4, 8, 12]
    );
    assert_eq!(cpu.arch.fault.as_ref().unwrap().pc, 16);
    assert!(cpu.lsq.is_empty());
}

#[test]
fn squashed_speculative_load_releases_load_queue_slot() {
    let config = OutOfOrderConfig {
        load_queue_entries: NonZeroUsize::new(2).unwrap(),
        ..OutOfOrderConfig::minimal()
    };
    let (cpu, _) = drive_with_config(
        &[0x00013083, 0x00009463, 0x00012283, 0x00012303, 0],
        config,
        |_| {},
    );
    assert!(cpu.metrics.load_queue_full_cycles > 0);
    assert_eq!(cpu.arch.registers[5], 0);
    assert_eq!(cpu.arch.registers[6], 41);
    assert_eq!(
        cpu.arch.commits.iter().map(|c| c.pc).collect::<Vec<_>>(),
        [0, 4, 12]
    );
    assert_eq!(cpu.arch.fault.as_ref().unwrap().pc, 16);
    assert!(cpu.lsq.is_empty());
}

#[test]
fn squashed_speculative_store_releases_store_queue_slot() {
    let config = OutOfOrderConfig {
        store_queue_entries: NonZeroUsize::new(1).unwrap(),
        ..OutOfOrderConfig::minimal()
    };
    let (cpu, requests) = drive_with_config(
        &[0x00013083, 0x00009463, 0x00012023, 0x00112223, 0],
        config,
        |_| {},
    );
    assert!(requests.iter().any(|(_, address, operation)| {
        *address == 260 && matches!(operation, Operation::Write { data } if data == &[41, 0, 0, 0])
    }));
    assert!(!requests.iter().any(|(_, address, operation)| {
        *address == 256 && matches!(operation, Operation::Write { .. })
    }));
    assert_eq!(
        cpu.arch.commits.iter().map(|c| c.pc).collect::<Vec<_>>(),
        [0, 4, 12]
    );
    assert_eq!(cpu.arch.fault.as_ref().unwrap().pc, 16);
    assert!(cpu.lsq.is_empty());
}

#[test]
fn forward_stage_delays_add_latency_without_changing_results() {
    let words = [0x00100093, 0x00108093, 0x00108093, 0];
    let (baseline, _) = drive(&words, |_| {});
    for config in [
        OutOfOrderConfig {
            fetch_to_decode_delay: 1,
            ..OutOfOrderConfig::minimal()
        },
        OutOfOrderConfig {
            decode_to_rename_delay: 1,
            ..OutOfOrderConfig::minimal()
        },
        OutOfOrderConfig {
            rename_to_iew_delay: 1,
            ..OutOfOrderConfig::minimal()
        },
        OutOfOrderConfig {
            iew_to_commit_delay: 1,
            ..OutOfOrderConfig::minimal()
        },
    ] {
        let (cpu, _) = drive_with_config(&words, config, |_| {});
        assert!(cpu.metrics.cycles > baseline.metrics.cycles);
        assert_eq!(cpu.arch.registers[1], 3);
        assert_eq!(
            cpu.arch.commits.iter().map(|c| c.pc).collect::<Vec<_>>(),
            [0, 4, 8]
        );
        assert_eq!(cpu.arch.fault.as_ref().unwrap().pc, 12);
    }
}

#[test]
fn backward_stage_delays_add_redirect_latency() {
    let branch = [0x00000463, 0x00900293, 0x00300313, 0];
    let (baseline, _) = drive(&branch, |_| {});
    let config = OutOfOrderConfig {
        commit_to_fetch_delay: 2,
        ..OutOfOrderConfig::minimal()
    };
    let (cpu, _) = drive_with_config(&branch, config, |_| {});
    assert!(cpu.metrics.cycles > baseline.metrics.cycles);
    assert_eq!(cpu.arch.registers[5], 0);
    assert_eq!(cpu.arch.registers[6], 3);
    assert_eq!(
        cpu.arch.commits.iter().map(|c| c.pc).collect::<Vec<_>>(),
        [0, 8]
    );
    assert_eq!(cpu.arch.fault.as_ref().unwrap().pc, 12);
    let fence = [0x0000100f, 0x00700293, 0];
    let (baseline, _) = drive(&fence, |_| {});
    let config = OutOfOrderConfig {
        commit_to_fetch_delay: 2,
        ..OutOfOrderConfig::minimal()
    };
    let (cpu, _) = drive_with_config(&fence, config, |_| {});
    assert!(cpu.metrics.cycles > baseline.metrics.cycles);
    assert_eq!(cpu.arch.registers[5], 7);
    assert_eq!(
        cpu.arch.commits.iter().map(|c| c.pc).collect::<Vec<_>>(),
        [0, 4]
    );
    assert_eq!(cpu.arch.fault.as_ref().unwrap().pc, 8);
}

#[test]
fn squashing_delayed_issue_entries_releases_source_registers() {
    let config = OutOfOrderConfig {
        rename_to_iew_delay: 2,
        physical_registers: NonZeroUsize::new(40).unwrap(),
        ..OutOfOrderConfig::minimal()
    };
    let (cpu, _) = drive_with_config(
        &[
            0x00100093, 0x00108093, 0x00000463, 0x00108093, 0x00300093, 0x00108093, 0,
        ],
        config,
        |_| {},
    );
    assert_eq!(cpu.arch.registers[1], 4);
    assert_eq!(
        cpu.arch.commits.iter().map(|c| c.pc).collect::<Vec<_>>(),
        [0, 4, 8, 16, 20]
    );
    assert_eq!(cpu.arch.fault.as_ref().unwrap().pc, 24);
    assert_eq!(cpu.rename.available(), 8);
}

#[test]
fn memory_dispatch_reserves_both_iq_and_lsq_capacity() {
    let config = OutOfOrderConfig {
        fetch_width: NonZeroUsize::new(2).unwrap(),
        fetch_depth: NonZeroUsize::new(16).unwrap(),
        decode_width: NonZeroUsize::new(2).unwrap(),
        rename_width: NonZeroUsize::new(2).unwrap(),
        dispatch_width: NonZeroUsize::new(2).unwrap(),
        issue_width: NonZeroUsize::new(2).unwrap(),
        commit_width: NonZeroUsize::new(2).unwrap(),
        issue_queue_entries: NonZeroUsize::new(1).unwrap(),
        load_queue_entries: NonZeroUsize::new(1).unwrap(),
        ..OutOfOrderConfig::minimal()
    };
    let (cpu, _) = drive_with_config(&[0x00013083, 0x00500193, 0x0000100f, 0], config, |_| {});
    assert!(cpu.metrics.issue_queue_full_cycles > 0);
    assert_eq!(cpu.arch.registers[1], 41);
    assert_eq!(cpu.arch.registers[3], 5);
    assert_eq!(
        cpu.arch.commits.iter().map(|c| c.pc).collect::<Vec<_>>(),
        [0, 4, 8]
    );
    assert_eq!(cpu.arch.fault.as_ref().unwrap().pc, 12);
}

#[test]
fn delayed_dispatch_reserves_load_queue_slots() {
    let config = OutOfOrderConfig {
        fetch_width: NonZeroUsize::new(2).unwrap(),
        fetch_depth: NonZeroUsize::new(8).unwrap(),
        decode_width: NonZeroUsize::new(2).unwrap(),
        rename_to_iew_delay: 2,
        load_queue_entries: NonZeroUsize::new(1).unwrap(),
        ..OutOfOrderConfig::minimal()
    };
    let (cpu, _) = drive_with_config(&[0x00013083, 0x00813183, 0], config, |_| {});
    assert!(cpu.metrics.load_queue_full_cycles > 0);
    assert_eq!(cpu.arch.registers[1], 41);
    assert_eq!(cpu.arch.registers[3], 41);
    assert_eq!(
        cpu.arch.commits.iter().map(|c| c.pc).collect::<Vec<_>>(),
        [0, 4]
    );
    assert_eq!(cpu.arch.fault.as_ref().unwrap().pc, 8);
    assert!(cpu.lsq.is_empty());
}

#[test]
fn ordered_atomic_cannot_bypass_a_buffered_store() {
    let (cpu, requests) = drive(&[0x00212023, 0x0001232f, 0], |_| {});
    let write = requests
        .iter()
        .find(|(_, _, op)| matches!(op, Operation::Write { .. }))
        .unwrap()
        .0;
    let atomic = requests
        .iter()
        .find(|(_, _, op)| matches!(op, Operation::Atomic { .. }))
        .unwrap()
        .0;
    assert!(atomic >= write + 7, "write={write} atomic={atomic}");
    assert_eq!(cpu.metrics.store_writes_completed, 1);
    assert_eq!(cpu.metrics.committed, 2);
}

#[test]
fn ordered_atomic_issues_through_lsq_at_rob_head() {
    let (cpu, requests) = drive(&[0x0001232f, 0], |_| {});
    assert!(
        requests
            .iter()
            .any(|(_, _, operation)| matches!(operation, Operation::Atomic { .. }))
    );
    assert_eq!(cpu.arch.registers[6], 41);
    assert_eq!(
        cpu.arch.commits.iter().map(|c| c.pc).collect::<Vec<_>>(),
        [0]
    );
    assert_eq!(cpu.arch.fault.as_ref().unwrap().pc, 4);
    assert!(cpu.lsq.is_empty());
}

#[test]
fn fetch_stage_predictor_history_advances_before_dispatch() {
    let config = OutOfOrderConfig {
        btb_entries: 16,
        direction_entries: 16,
        history_bits: 4,
        fetch_to_decode_delay: 3,
        ..OutOfOrderConfig::minimal()
    };
    let mut observed = false;
    let (cpu, _) = drive_with_config(&[0x01400493, 0xfff48493, 0xfe049ee3, 0], config, |cpu| {
        let fetched = cpu
            .fetch_queue
            .items()
            .find(|entry| entry.pc == 8 && entry.prediction.taken);
        if fetched.is_some() {
            assert_eq!(cpu.predictor.history_value() & 1, 1);
            observed = true;
        }
    });
    assert!(observed);
    assert_eq!(cpu.arch.registers[9], 0);
    assert_eq!(cpu.arch.fault.as_ref().unwrap().pc, 12);
}

#[test]
fn aligned_fetch_reuses_unconsumed_bytes_across_edges() {
    for (pc, width) in [(0, 8), (4, 8), (12, 2), (60, 1)] {
        let mut cpu = OutOfOrderCore::configured(
            ArchState::new(pc, 256).with_trace(true),
            CpuClock::new(Tick(1)).unwrap(),
            OutOfOrderConfig {
                fetch_width: NonZeroUsize::new(width).unwrap(),
                ..OutOfOrderConfig::default()
            },
        );
        let actions = cpu.on_event(0, SourceEvent::Wake);
        let SourceAction::Send {
            id,
            address,
            operation: Operation::Fetch { size },
            ..
        } = actions[0]
        else {
            panic!()
        };
        assert_eq!((address.0, size), (0, 64));
        let bytes = (0..16u32)
            .flat_map(|i| ((i << 20) | 0x93).to_le_bytes())
            .collect::<Vec<_>>();
        cpu.on_event(
            1,
            SourceEvent::Response(Response {
                source: 0,
                id,
                result: ResponseResult::ReadData(bytes.into()),
            }),
        );
        let count = (64 - pc) as usize / 4;
        let last = count.div_ceil(width);
        for edge in 1..=last {
            let actions = cpu.on_event(edge as u64, SourceEvent::Wake);
            assert_eq!(cpu.metrics.fetched, (edge * width).min(count) as u64);
            let sends = actions
                .iter()
                .filter_map(|action| match action {
                    SourceAction::Send {
                        address,
                        operation: Operation::Fetch { size },
                        ..
                    } => Some((address.0, *size)),
                    _ => None,
                })
                .collect::<Vec<_>>();
            if edge == last {
                assert_eq!(sends, [(64, 64)]);
            } else {
                assert!(sends.is_empty());
            }
        }
        cpu.pause_fetch(true);
        for edge in last + 1..=last + 24 {
            cpu.on_event(edge as u64, SourceEvent::Wake);
        }
        assert_eq!(
            cpu.arch.commits.iter().map(|c| c.pc).collect::<Vec<_>>(),
            (pc..64).step_by(4).collect::<Vec<_>>()
        );
        assert_eq!(cpu.arch.registers[1], 15);
    }
}

#[test]
fn aligned_fetch_shrinks_at_both_ends_of_ram() {
    let mut cpu = OutOfOrderCore::configured(
        ArchState::new(4, 256).with_trace(true),
        CpuClock::new(Tick(1)).unwrap(),
        OutOfOrderConfig::default(),
    );
    cpu.instruction_access = Some(Arc::new(PortAccess::test_ram(4..28)));
    for (tick, (base, size)) in [(4, 4), (8, 8), (16, 8), (24, 4), (28, 4)]
        .into_iter()
        .enumerate()
    {
        let actions = cpu.on_event(tick as u64, SourceEvent::Wake);
        let SourceAction::Send {
            id,
            address,
            operation: Operation::Fetch { size: request },
            ..
        } = actions[0]
        else {
            panic!()
        };
        assert_eq!((address.0, request), (base, size));
        let result = if base == 28 {
            cpu.pause_fetch(true);
            ResponseResult::Fault(TargetFault::Unmapped)
        } else {
            ResponseResult::ReadData(0x00108093u32.to_le_bytes().repeat(size / 4).into())
        };
        cpu.on_event(
            tick as u64 + 1,
            SourceEvent::Response(Response {
                source: 0,
                id,
                result,
            }),
        );
    }
    for tick in 5..=40 {
        cpu.on_event(tick, SourceEvent::Wake);
    }
    assert_eq!(cpu.arch.registers[1], 6);
    assert_eq!(cpu.arch.fault.as_ref().unwrap().pc, 28);
}

#[test]
fn predicted_loop_reuses_the_resident_fetch_block() {
    let mut cpu = OutOfOrderCore::configured(
        ArchState::new(4, 256).with_budget(12).with_trace(true),
        CpuClock::new(Tick(1)).unwrap(),
        OutOfOrderConfig::default(),
    );
    cpu.predictor.train_without_history(
        8,
        true,
        4,
        false,
        cpu.predictor.lookup(8),
        ReturnStackAction::None,
    );
    let actions = cpu.on_event(0, SourceEvent::Wake);
    let SourceAction::Send {
        id,
        address,
        operation: Operation::Fetch { size },
        ..
    } = actions[0]
    else {
        panic!()
    };
    assert_eq!((address.0, size), (0, 64));
    let mut words = [0u32; 16];
    words[1] = 0x00108093;
    words[2] = 0xffdff06f;
    let bytes = words
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect::<Vec<_>>();
    cpu.on_event(
        1,
        SourceEvent::Response(Response {
            source: 0,
            id,
            result: ResponseResult::ReadData(bytes.into()),
        }),
    );
    for tick in 1..=40 {
        let actions = cpu.on_event(tick, SourceEvent::Wake);
        assert!(
            actions
                .iter()
                .all(|a| !matches!(a, SourceAction::Send { .. }))
        );
        if tick <= 5 {
            assert_eq!(cpu.metrics.fetched, 2 * tick);
        }
    }
    assert_eq!(cpu.arch.registers[1], 6);
    assert_eq!(cpu.metrics.branch_redirects, 0);
}

#[test]
fn fetch_respects_available_slots() {
    check_fetch_window(3, 16, 16);
    check_fetch_window(4, 16, 16);
}

#[test]
fn fetch_respects_buffer_capacity() {
    check_fetch_window(4, 12, 8);
    check_fetch_window(4, 8, 8);
}

fn check_fetch_window(depth: usize, capacity: usize, expected: usize) {
    let config = OutOfOrderConfig {
        fetch_width: NonZeroUsize::new(4).unwrap(),
        fetch_depth: NonZeroUsize::new(depth).unwrap(),
        fetch_buffer_bytes: NonZeroUsize::new(capacity).unwrap(),
        fetch_to_decode_delay: 3,
        ..OutOfOrderConfig::minimal()
    };
    let mut words = [0x00108093; 12];
    words[7] = 0;
    let (cpu, requests) = drive_with_config(&words, config, |_| {});
    assert!(
        matches!(requests[0], (0, 0, Operation::Fetch { size }) if size == expected),
        "{requests:?}"
    );
    assert!(
        requests
            .iter()
            .all(|(_, _, op)| matches!(op, Operation::Fetch { size } if *size <= expected))
    );
    assert!(cpu.metrics.fetch_queue_full_cycles > 0);
    assert_eq!(cpu.arch.registers[1], 7);
    assert_eq!(
        cpu.arch.commits.iter().map(|c| c.pc).collect::<Vec<_>>(),
        [0, 4, 8, 12, 16, 20, 24]
    );
    assert_eq!(cpu.arch.fault.as_ref().unwrap().pc, 28);
}

#[test]
fn fetch_queue_entries_backpressures_through_ftq() {
    let config = OutOfOrderConfig {
        fetch_width: NonZeroUsize::new(2).unwrap(),
        fetch_depth: NonZeroUsize::new(8).unwrap(),
        decode_width: NonZeroUsize::new(2).unwrap(),
        fetch_to_decode_delay: 2,
        fetch_queue_entries: NonZeroUsize::new(1).unwrap(),
        ..OutOfOrderConfig::minimal()
    };
    let mut buffered_in_ftq = false;
    let (cpu, _) = drive_with_config(&[0x00100093, 0x00108093, 0x00108093, 0], config, |cpu| {
        assert!(cpu.fetch_queue.len() <= 1);
        if !cpu.ftq.is_empty() {
            buffered_in_ftq = true;
        }
    });
    assert!(buffered_in_ftq);
    assert_eq!(cpu.arch.registers[1], 3);
    assert_eq!(
        cpu.arch.commits.iter().map(|c| c.pc).collect::<Vec<_>>(),
        [0, 4, 8]
    );
    assert_eq!(cpu.arch.fault.as_ref().unwrap().pc, 12);
}
