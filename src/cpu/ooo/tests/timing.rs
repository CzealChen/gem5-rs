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
