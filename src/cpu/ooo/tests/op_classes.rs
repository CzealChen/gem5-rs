use super::*;

#[test]
fn dedicated_divider_allows_parallel_multiply() {
    for (dedicated, issued) in [(false, 1), (true, 2)] {
        let mut config = serde_json::to_value(OutOfOrderConfig::minimal()).unwrap();
        for field in [
            "fetch_width",
            "decode_width",
            "rename_width",
            "dispatch_width",
        ] {
            config[field] = 2.into();
        }
        config["divide_latency"] = 4.into();
        if dedicated {
            config["divide_units"] = 1.into();
        }
        let config = serde_json::from_value(config).unwrap();
        let (cpu, _) = drive_with_config(&[0x020040b3, 0x020001b3], config, |cpu| {
            if cpu.last_event == Some(1) {
                assert_eq!(cpu.metrics.issued, issued);
            }
        });
        assert_eq!(cpu.arch.registers[1], u64::MAX);
        assert_eq!(cpu.metrics.committed, 2);
    }
}

#[test]
fn data_fence_issues_alongside_an_alu_and_finishes_in_one_cycle() {
    let two = NonZeroUsize::new(2).unwrap();
    let config = OutOfOrderConfig {
        fetch_depth: two,
        fetch_width: two,
        decode_width: two,
        rename_width: two,
        dispatch_width: two,
        issue_width: two,
        alu_units: NonZeroUsize::MIN,
        alu_latency: NonZeroUsize::new(5).unwrap(),
        issue_to_execute_delay: 1,
        ..OutOfOrderConfig::minimal()
    };
    let (cpu, _) = drive_with_config(&[0x0ff0000f, 0x00100093], config, |cpu| {
        match cpu.last_event {
            Some(1) => assert_eq!(cpu.metrics.issued, 2),
            Some(2) => assert_eq!(cpu.metrics.committed, 1),
            _ => (),
        }
    });
    assert_eq!(cpu.metrics.alu_unit_cycles, 1);
    assert_eq!(cpu.arch.registers[1], 1);
}

#[test]
fn system_issue_waits_for_dispatch_and_authorization_then_uses_its_decoded_latency() {
    for (word, latency) in [(0x3400d0f3, 1), (0x30200073, 5), (0x10200073, 5)] {
        let config = OutOfOrderConfig {
            rename_to_iew_delay: 2,
            commit_to_iew_delay: 3,
            issue_to_execute_delay: 1,
            alu_latency: NonZeroUsize::new(5).unwrap(),
            ..OutOfOrderConfig::minimal()
        };
        let mut arch = ArchState::new(0, 256).with_budget(1);
        arch.machine = Some(crate::machine::Machine::default());
        let (cpu, _) = drive_core(&[word], arch, config, |cpu| {
            let edge = cpu.last_event.unwrap();
            assert_eq!(cpu.metrics.iew_dispatched, u64::from(edge >= 3));
            assert_eq!(cpu.metrics.issued, u64::from(edge >= 7));
        });
        assert_eq!(cpu.metrics.committed, 1);
        assert_eq!(cpu.last_event, Some(7 + latency));
    }
}

#[test]
fn zero_issue_delay_preserves_alu_latency_for_privileged_returns() {
    let config = OutOfOrderConfig {
        alu_latency: NonZeroUsize::new(5).unwrap(),
        ..OutOfOrderConfig::minimal()
    };
    let mut arch = ArchState::new(0, 256).with_budget(1);
    arch.machine = Some(crate::machine::Machine::default());
    let (cpu, _) = drive_core(&[0x30200073], arch, config, |_| {});
    assert_eq!(cpu.last_event, Some(5));
    assert_eq!(cpu.metrics.alu_unit_cycles, 1);
}

#[test]
fn rv64_nop_issues_and_writes_back_as_integer_addi() {
    let config = OutOfOrderConfig {
        issue_to_execute_delay: 1,
        alu_latency: NonZeroUsize::new(5).unwrap(),
        ..OutOfOrderConfig::minimal()
    };
    let arch = ArchState::new(0, 256).with_budget(1);
    let (cpu, _) = drive_core(&[0x00000013], arch, config, |_| {});
    assert_eq!(cpu.metrics.issued, 1);
    assert_eq!(cpu.metrics.alu_unit_cycles, 1);
    assert_eq!(cpu.metrics.writebacks, 1);
    assert_eq!(cpu.metrics.committed, 1);
    assert_eq!(cpu.last_event, Some(6));
}

#[test]
fn system_exceptions_issue_without_an_alu_and_fault_precisely() {
    for word in [0x00000073, 0x00100073, 0x10500073, 0x12000073] {
        let config = OutOfOrderConfig {
            issue_to_execute_delay: 2,
            alu_latency: NonZeroUsize::new(5).unwrap(),
            ..OutOfOrderConfig::minimal()
        };
        let (cpu, _) = drive_with_config(&[word], config, |_| {});
        assert_eq!(cpu.metrics.issued, 1);
        assert_eq!(cpu.metrics.alu_unit_cycles, 0);
        assert_eq!(cpu.metrics.committed, 0);
        assert_eq!(cpu.arch.fault.unwrap().pc, 0);
        assert_eq!(cpu.last_event, Some(3));
    }
}
