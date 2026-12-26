use super::*;

#[test]
fn stopped_core_accounts_for_a_late_load_without_writeback() {
    let mut cpu = timing::one_block(OutOfOrderConfig::minimal(), 1, &[0x00013083]);
    let request = wake_and_accept(&mut cpu, 1)
        .iter()
        .find_map(submitted)
        .unwrap();
    cpu.on_stop();
    cpu.on_stop();
    let response = Response {
        source: 0,
        id: request.id,
        result: ResponseResult::ReadData(42u64.to_le_bytes().into()),
    };
    assert!(cpu.on_event(2, SourceEvent::Response(response)).is_empty());
    assert_eq!(cpu.metrics.loads_sent, 1);
    assert_eq!(cpu.metrics.loads_cancelled, 1);
    assert_eq!(cpu.metrics.loads_completed, 0);
    assert!(cpu.data_requests.is_empty());
    assert!(cpu.pending_writebacks.is_empty());
}

#[test]
fn ordered_store_retry_blocks_loads_through_device_ordering_only() {
    let config = OutOfOrderConfig {
        fetch_depth: NonZeroUsize::new(4).unwrap(),
        fetch_width: NonZeroUsize::new(4).unwrap(),
        multiply_latency: NonZeroUsize::new(6).unwrap(),
        ..OutOfOrderConfig::minimal()
    };
    let mut cpu = timing::one_block(config, 1, &[0x022100b3, 0x00213023, 0x00813183, 0x13]);
    cpu.access = Some(Arc::new(PortAccess::default()));
    cpu.mem_dep.violation(4, 8, 1);
    for edge in 1..=4 {
        cpu.on_event(edge, SourceEvent::Wake);
    }
    assert_eq!(cpu.metrics.iew_dispatched, 4);
    assert_eq!(cpu.metrics.loads_sent, 0);
    assert!(cpu.metrics.memory_order_wait_events > 0);
    assert_eq!(cpu.metrics.store_set_predictions, 0);
    assert_eq!(cpu.metrics.store_set_wait_events, 0);
}

#[test]
fn atomic_pairs_reserve_their_queue_until_feedback() {
    for (word, load) in [(0x0001232f, false), (0x181132af, false), (0x100132af, true)] {
        let config = OutOfOrderConfig {
            rename_to_iew_delay: 2,
            iew_to_commit_delay: 4,
            iew_to_rename_delay: 3,
            commit_to_iew_delay: 2,
            load_queue_entries: NonZeroUsize::new(1).unwrap(),
            store_queue_entries: NonZeroUsize::new(1).unwrap(),
            ..OutOfOrderConfig::minimal()
        };
        let mut retirement = None;
        let mut second = None;
        let mut reserved = None;
        let (cpu, requests) = drive_with_config(&[word, word, 0], config, |cpu| {
            let cycle = cpu.last_event.unwrap();
            if cpu.metrics.committed == 1 {
                retirement.get_or_insert(cycle);
            }
            if cpu.metrics.dispatched >= 2 {
                second.get_or_insert(cycle);
            } else if cpu.metrics.dispatched == 1 {
                reserved.get_or_insert((cpu.load_queue_used(), cpu.store_queue_used()));
            }
        });
        assert_eq!(cpu.metrics.committed, 2);
        assert_eq!(reserved.unwrap(), if load { (1, 0) } else { (0, 1) });
        let sent = requests
            .iter()
            .find(|(_, _, op)| matches!(op, Operation::Atomic { .. }))
            .unwrap()
            .0;
        assert_eq!(
            second.unwrap(),
            if load {
                retirement.unwrap() + 5
            } else {
                sent + 7 + 3
            }
        );
    }
}

#[test]
fn independent_ram_read_passes_load_waiting_for_its_address() {
    for machine in [false, true] {
        let mut arch = ArchState::new(0, 256).with_budget(4);
        if machine {
            arch.machine = Some(crate::machine::Machine::default());
        }
        let (cpu, requests) = drive_core(
            &[0x00002283, 0x0d728293, 0x0002a303, 0x10802383, 0],
            arch,
            OutOfOrderConfig::minimal(),
            |_| {},
        );
        let reads = requests
            .into_iter()
            .filter_map(|(_, address, op)| matches!(op, Operation::Read { .. }).then_some(address))
            .collect::<Vec<_>>();
        assert_eq!(reads, [0, 264, 256]);
        assert_eq!(cpu.metrics.memory_order_violations, 0);
        assert_eq!(cpu.arch.registers[6..8], [41, 41]);
    }
}

#[test]
fn overlapping_loads_replay_only_on_external_invalidation() {
    use crate::memory::CpuSource;
    for (sent, address, violations, delay) in [
        (2, 256, 1, 0),
        (3, 256, 1, 0),
        (2, 260, 0, 0),
        (3, 260, 0, 0),
        (2, 256, 1, 3),
        (3, 256, 1, 3),
    ] {
        let config = OutOfOrderConfig {
            iew_to_commit_delay: delay,
            commit_to_iew_delay: delay,
            ..OutOfOrderConfig::minimal()
        };
        let mut invalidated = false;
        let (cpu, requests) = drive_with_config(
            &[0x00002283, 0x0d728293, 0x0002a303, 0x10002383, 0],
            config,
            |cpu| {
                if !invalidated && cpu.metrics.loads_sent == sent {
                    let at = Tick(cpu.last_event.unwrap());
                    cpu.on_invalidation(at, crate::address::PhysicalAddress(address), 4);
                    if sent == 3 && violations == 1 && delay == 0 {
                        let mut withdrawals = Vec::new();
                        cpu.drain_withdrawals(at, &mut |id, due| withdrawals.push((id, due)));
                        assert!(withdrawals.contains(&(3, at)));
                        cpu.drain_withdrawals(at, &mut |_, _| panic!("duplicate withdrawal"));
                    }
                    invalidated = true;
                }
            },
        );
        assert!(invalidated);
        assert_eq!(cpu.metrics.memory_order_violations, violations);
        assert_eq!(cpu.metrics.committed, 4);
        assert_eq!(
            requests
                .iter()
                .filter(|(_, addr, op)| *addr == 256 && matches!(op, Operation::Read { .. }))
                .count(),
            2 + violations as usize
        );
    }
}

#[test]
fn machine_load_replays_when_an_unresolved_store_aliases() {
    for delay in [0, 2] {
        let config = OutOfOrderConfig {
            iew_to_commit_delay: delay,
            commit_to_iew_delay: delay,
            ..OutOfOrderConfig::minimal()
        };
        let mut arch = ArchState::new(0, 256).with_budget(5);
        arch.machine = Some(crate::machine::Machine::default());
        let (cpu, _) = drive_core(
            &[
                0x00002283, 0x0d728293, 0x00700313, 0x0062a023, 0x10002383, 0,
            ],
            arch,
            config,
            |_| {},
        );
        assert_eq!(cpu.metrics.memory_order_violations, 1);
        assert_eq!(cpu.arch.registers[7], 7);
    }
}

#[test]
fn translated_aliases_replay_the_oldest_physically_overlapping_load() {
    use crate::address::PhysicalAddress;
    let mut lsq = Lsq::new(2, 1);
    lsq.allocate_store(0, 0, 0x00213023, [None; 2]);
    for (seq, va, pa) in [(1, 0x1008, 0x8008), (2, 0x2004, 0x8004)] {
        lsq.allocate_load(seq, seq * 4, 0x10002383, [None; 2]);
        lsq.set_translation(seq, Some(Ok(PhysicalAddress(pa))));
        lsq.set_load_access(seq, VirtualAddress(va), 4);
    }
    lsq.set_translation(0, Some(Ok(PhysicalAddress(0x8000))));
    assert_eq!(lsq.violation(0, VirtualAddress(0x3000), 8, 0), Some((2, 8)));
}

#[test]
fn device_reads_wait_for_the_older_response_and_commit_authorization() {
    for delay in [0, 2] {
        let config = OutOfOrderConfig {
            commit_to_iew_delay: delay,
            issue_to_execute_delay: delay,
            ..OutOfOrderConfig::minimal()
        };
        let access = Arc::new(PortAccess::default());
        let (cpu, requests) = drive_with_config(
            &[0x00002283, 0x0d728293, 0x0002a303, 0x10802383, 0],
            config,
            |cpu| {
                cpu.access = Some(access.clone());
            },
        );
        let reads = requests
            .into_iter()
            .filter_map(|(at, address, op)| {
                matches!(op, Operation::Read { .. }).then_some((at, address))
            })
            .collect::<Vec<_>>();
        assert_eq!(
            reads
                .iter()
                .map(|(_, address)| *address)
                .collect::<Vec<_>>(),
            [0, 256, 264]
        );
        assert!(reads[2].0 >= reads[1].0 + 7 + delay as u64);
        assert_eq!(cpu.metrics.committed, 4);
    }
}

#[test]
fn atomic_requests_consume_only_their_own_cache_port() {
    for (word, load) in [(0x100132af, true), (0x181132af, false), (0x0001232f, false)] {
        let config = OutOfOrderConfig {
            cache_load_ports: NonZeroUsize::MIN,
            cache_store_ports: NonZeroUsize::MIN,
            ..OutOfOrderConfig::minimal()
        };
        let mut cpu = timing::one_block(config, 1, &[word]);
        let actions = cpu.on_event(1, SourceEvent::Wake);
        assert!(actions.iter().any(|a| matches!(
            a,
            SourceAction::Send {
                operation: Operation::Atomic { .. },
                ..
            }
        )));
        assert_eq!(cpu.fu_pool.store_port_available(), load);
        assert_eq!(cpu.fu_pool.load_port_available(), !load);
    }
}

#[test]
fn atomic_and_regular_memory_operations_contend_only_for_matching_slots() {
    for (atomic, load) in [(0x100132af, true), (0x181132af, false), (0x0001232f, false)] {
        for (next, read) in [(0x00813183, true), (0x00213423, false)] {
            let config = OutOfOrderConfig {
                rename_to_iew_delay: 3,
                load_queue_entries: NonZeroUsize::MIN,
                store_queue_entries: NonZeroUsize::MIN,
                ..OutOfOrderConfig::minimal()
            };
            let (cpu, _) = drive_with_config(&[atomic, next, 0], config, |_| {});
            assert_eq!(cpu.metrics.committed, 2);
            assert_eq!(cpu.metrics.load_queue_full_cycles > 0, read && load);
            assert_eq!(cpu.metrics.store_queue_full_cycles > 0, !read && !load);
        }
    }
}

#[test]
fn repeated_conflicts_do_not_replay_an_already_pending_victim_twice() {
    let config = OutOfOrderConfig {
        iew_to_commit_delay: 3,
        commit_to_iew_delay: 1,
        ..OutOfOrderConfig::minimal()
    };
    let (cpu, _) = drive_with_config(
        &[
            0x00002283, 0x0d728293, 0x00700313, 0x0002a023, 0x0062a023, 0x10002383, 0,
        ],
        config,
        |_| {},
    );
    assert_eq!(cpu.arch.registers[7], 7);
    assert_eq!(cpu.metrics.memory_order_violations, 1);
}
