use super::*;

fn one_block(config: OutOfOrderConfig, period: u64, words: &[u32]) -> OutOfOrderCore {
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
    let mut cpu = one_block(OutOfOrderConfig::default(), 3, &[0x00100093]);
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
                    ..OutOfOrderConfig::default()
                };
                let mut cpu = one_block(config, period, &[0x00100093]);
                let decoded = 1 + fetch;
                let renamed = decoded + decode;
                let issued = renamed + rename;
                let retired = issued + 1 + commit;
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
fn redirect_visibility_respects_fetch_phase() {
    for period in [1, 3] {
        for delay in 0..=2 {
            for (word, target) in [(0x00000463, 8), (0x0330000f, 4)] {
                let config = OutOfOrderConfig {
                    iew_to_fetch_delay: if target == 8 { delay } else { 0 },
                    commit_to_fetch_delay: if target == 4 { delay } else { 0 },
                    ..OutOfOrderConfig::default()
                };
                let mut cpu = one_block(config, period, &[word]);
                cpu.on_event(period, SourceEvent::Wake);
                assert_eq!(cpu.fetch_hold_until, (1 + delay as u64) * period);
                cpu.pause_fetch(false);
                for edge in 2..=1 + (delay as u64).max(1) {
                    let actions = cpu.on_event(edge * period, SourceEvent::Wake);
                    assert_eq!(actions.iter().any(|a|matches!(a,SourceAction::Send {address,operation:Operation::Fetch{..},..} if address.0==target)),edge==1+(delay as u64).max(1));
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
        ..OutOfOrderConfig::default()
    }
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
        cpu.fetch_step(at, &mut Vec::new()).unwrap();
        cpu.decode_step(at);
        cpu.rename_step(at);
    }
    assert_eq!(cpu.dispatch_queue.len(), 4);
    assert!(!cpu.dispatch_queue.has_space());
    assert_eq!(cpu.queued_memory(MemoryKind::Load), 1);
    assert_eq!(cpu.queued_memory(MemoryKind::Store), 1);
    assert_eq!(cpu.queued_iq(), 2);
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
        cpu.free_list.len(),
        cpu.config.physical_registers.get() - 32
    );
    cpu.on_event(2, SourceEvent::Wake);
    assert_eq!(cpu.arch.pc, 16);
    assert!(cpu.checkpoint_ready());
}

#[test]
fn fetch_backlog_shares_one_delivery_budget() {
    let mut cpu = one_block(OutOfOrderConfig::default(), 1, &[0x13]);
    assert!(cpu.ftq.push(FetchTarget {
        instructions: VecDeque::from([Fetched {
            pc: 4,
            prediction: cpu.predictor.lookup(4),
            word: Ok(0x13),
            branch_history: None,
            history_before: 0
        }])
    }));
    for at in 1..=2 {
        cpu.fetch_step(at, &mut Vec::new()).unwrap();
        assert_eq!(cpu.fetch_queue.len(), at as usize);
        assert_eq!(cpu.ftq.instructions_len(), 2 - at as usize);
    }
}
