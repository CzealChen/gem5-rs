use super::*;

#[test]
fn immediate_fetch_fault_counts_the_detection_edge() {
    for latency in [0, 1, 3] {
        let mut arch = ArchState::new(2, 256).with_trace(true);
        arch.machine = Some(crate::machine::Machine::default());
        let mut cpu = OutOfOrderCore::configured(
            arch,
            CpuClock::new(Tick(3)).unwrap(),
            OutOfOrderConfig {
                fetch_trap_latency: latency,
                ..OutOfOrderConfig::default()
            },
        );
        for edge in 0..=latency {
            let actions = cpu.on_event(edge as u64 * 3, SourceEvent::Wake);
            cpu.pause_fetch(true);
            assert_eq!(
                actions
                    .iter()
                    .any(|a| matches!(a, SourceAction::ClearReservation)),
                edge == latency
            );
            assert_eq!(
                cpu.metrics.fetch_trap_wait_cycles,
                (edge + 1).min(latency) as u64
            );
        }
    }
}

#[test]
fn fetch_fault_latency_precedes_trap_and_feedback() {
    for period in [1, 3] {
        for (fetch, trap, feedback) in [(0, 0, 0), (2, 0, 0), (0, 3, 0), (2, 3, 2)] {
            let config = OutOfOrderConfig {
                fetch_trap_latency: fetch,
                trap_latency: trap,
                commit_to_fetch_delay: feedback,
                ..OutOfOrderConfig::default()
            };
            let mut arch = ArchState::new(64, 256).with_trace(true);
            arch.machine = Some(crate::machine::Machine::default());
            let mut cpu =
                OutOfOrderCore::configured(arch, CpuClock::new(Tick(period)).unwrap(), config);
            let actions = cpu.on_event(0, SourceEvent::Wake);
            let SourceAction::Send { id, .. } = actions[0] else {
                panic!()
            };
            cpu.on_event(
                1,
                SourceEvent::Response(Response {
                    source: 0,
                    id,
                    result: ResponseResult::Fault(TargetFault::Unmapped),
                }),
            );
            let applied = 1 + fetch + trap;
            let restart = applied + feedback.max(1);
            for edge in 1..=restart {
                let actions = cpu.on_event(edge as u64 * period, SourceEvent::Wake);
                assert_eq!(
                    actions
                        .iter()
                        .filter(|action| matches!(action, SourceAction::ClearReservation))
                        .count(),
                    usize::from(edge == applied)
                );
                let state = cpu.arch.machine.as_ref().unwrap().snapshot();
                assert_eq!(
                    state.mepc,
                    if edge < applied { 0 } else { 64 },
                    "edge={edge} fetch={fetch} trap={trap}"
                );
                if edge < applied {
                    assert!(!cpu.checkpoint_ready());
                }
                if edge >= applied {
                    assert_eq!(state.mcause, 1);
                    assert_eq!(state.mtval, 64);
                }
                assert_eq!(
                    actions
                        .iter()
                        .any(|a| matches!(a,SourceAction::Send {address,..} if address.0==0)),
                    edge == restart
                );
            }
            assert_eq!(cpu.metrics.fetch_trap_wait_cycles, fetch as u64);
            assert_eq!(cpu.metrics.trap_wait_cycles, trap as u64);
            assert_eq!(
                cpu.metrics.restart_wait_cycles,
                feedback.saturating_sub(1) as u64
            );
            assert_eq!(cpu.arch.committed, 0);
        }
    }
}

#[test]
fn oldest_data_fault_precedes_illegal_instruction_and_interrupt() {
    let line = std::rc::Rc::new(std::cell::Cell::new(false));
    let mut arch = ArchState::new(0, 256).with_trace(true).with_budget(9);
    arch.machine = Some(crate::machine::Machine::default());
    arch.machine_external = Some(line.clone());
    let config = OutOfOrderConfig {
        trap_latency: 4,
        fetch_trap_latency: 9,
        squash_width: NonZeroUsize::new(1),
        ..OutOfOrderConfig::default()
    };
    let words = [
        0x02000093, 0x30509073, 0x80000093, 0x30409073, 0x30046073, 0x00113283, 0, 0x00700213,
        0x01c00093, 0x34109073, 0x30200073,
    ];
    let mut waiting = None;
    let mut contested = false;
    let mut trapped = false;
    let (cpu, _) = drive_core(&words, arch, config, |cpu| {
        if cpu.trap_ready_at.is_some() && !trapped {
            waiting.get_or_insert(cpu.last_event.unwrap());
            assert!(!cpu.checkpoint_ready());
            if cpu.rob.values().any(|e| e.pc == 24 && e.fault.is_some()) {
                assert!(cpu.rob.values().any(|e| e.pc == 20 && e.fault.is_some()));
                line.set(true);
                contested = true;
            }
        }
        if cpu.arch.pc == 32 && !trapped {
            let state = cpu.arch.machine.as_ref().unwrap().snapshot();
            assert_eq!(state.mcause, 4);
            assert_eq!(state.mepc, 20);
            assert_eq!(state.mtval, 257);
            assert_eq!(cpu.last_event.unwrap() - waiting.unwrap(), 4);
            assert_eq!(cpu.arch.committed, 5);
            line.set(false);
            trapped = true;
        }
    });
    assert!(contested && trapped);
    assert_eq!(cpu.arch.registers[4], 7);
    assert_eq!(cpu.arch.registers[5], 0);
    assert_eq!(cpu.metrics.trap_wait_cycles, 4);
    assert_eq!(
        cpu.arch.commits.iter().map(|c| c.pc).collect::<Vec<_>>(),
        [0, 4, 8, 12, 16, 32, 36, 40, 28]
    );
}
