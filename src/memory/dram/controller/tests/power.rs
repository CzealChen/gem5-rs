use super::*;

#[test]
fn sleeping_medium_cannot_restore_into_an_always_awake_device() {
    let mut source =
        Controller::<u8>::new(config().with_powerdown(true), settings(), Tick(0)).unwrap();
    source.advance(Tick(0)).unwrap();
    let saved = source.save().unwrap();
    let mut target =
        Controller::<u8>::new(config().with_powerdown(false), settings(), Tick(0)).unwrap();
    let mut restored = false;
    let result = target.restore(saved, || {
        restored = true;
        Ok(())
    });
    assert!(result.is_err());
    assert!(!restored);
    target.advance(Tick(1000)).unwrap();
    assert_eq!(target.statistics().precharge_ticks, 1000);
}

#[test]
fn active_powerdown_wakes_with_txp_and_records_state_time() {
    let mut controller =
        Controller::new(config().with_powerdown(true), settings(), Tick(0)).unwrap();
    controller
        .medium
        .device_mut()
        .commit(
            Command::Activate {
                bank: Bank(0),
                row: Row(0),
            },
            Tick(0),
        )
        .unwrap();
    controller.advance(Tick(0)).unwrap();
    controller
        .admit_read(Tick(1000), PhysicalAddress(0), 8)
        .unwrap()
        .unwrap()
        .commit(TargetRequestId(0), 0);
    let advance = controller.advance(Tick(1000)).unwrap();
    assert_eq!(controller.statistics().active_powerdown_ticks, 1000);
    assert_eq!(
        advance.commands.first().map(|command| command.command),
        Some(Command::Read {
            bank: Bank(0),
            row: Row(0),
        })
    );
    assert_eq!(
        advance.commands.first().map(|command| command.issue_at),
        Some(Tick(28_320))
    );
}

#[test]
fn precharge_powerdown_wakes_with_txp_before_activation() {
    let mut controller =
        Controller::new(config().with_powerdown(true), settings(), Tick(0)).unwrap();
    controller.advance(Tick(0)).unwrap();
    controller
        .admit_read(Tick(1000), PhysicalAddress(0), 8)
        .unwrap()
        .unwrap()
        .commit(TargetRequestId(0), 0);
    let advance = controller.advance(Tick(1000)).unwrap();
    assert_eq!(controller.statistics().precharge_powerdown_ticks, 1000);
    assert_eq!(
        advance.commands.first().map(|command| command.command),
        Some(Command::Activate {
            bank: Bank(0),
            row: Row(0),
        })
    );
    assert_eq!(
        advance.commands.first().map(|command| command.issue_at),
        Some(Tick(7000))
    );
}

#[test]
fn precharge_powerdown_enters_self_refresh_at_refresh_due_and_exits_with_txs() {
    let mut controller =
        Controller::new(config().with_powerdown(true), settings(), Tick(0)).unwrap();
    controller.advance(Tick(0)).unwrap();
    let refresh_due = Tick(7_785_840);
    controller.advance(refresh_due).unwrap();
    assert_eq!(
        controller.statistics().precharge_powerdown_ticks,
        refresh_due.0
    );
    assert_eq!(controller.statistics().self_refresh_ticks, 0);
    assert_eq!(controller.next_wake(), None);
    controller
        .admit_read(Tick(8_000_000), PhysicalAddress(0), 8)
        .unwrap()
        .unwrap()
        .commit(TargetRequestId(0), 0);
    let advance = controller.advance(Tick(8_000_000)).unwrap();
    assert_eq!(
        controller.statistics().self_refresh_ticks,
        8_000_000 - refresh_due.0
    );
    assert_eq!(
        advance.commands,
        vec![PreparedCommand {
            command: Command::Refresh { rank: RankSlot(0) },
            issue_at: Tick(8_340_000),
        }]
    );
}

#[test]
fn energy_statistics_cover_precharge_and_active_standby() {
    let mut idle = Controller::<u8>::new(config(), settings(), Tick(0)).unwrap();
    idle.advance(Tick(1000)).unwrap();
    let stats = idle.statistics();
    assert_eq!(stats.active_ticks, 0);
    assert_eq!(stats.precharge_ticks, 1000);
    assert_eq!(stats.background_energy_pj, 40);
    assert_eq!(
        stats.energy_pj,
        stats.activation_energy_pj
            + stats.precharge_energy_pj
            + stats.read_energy_pj
            + stats.write_energy_pj
            + stats.refresh_energy_pj
            + stats.background_energy_pj
    );
    assert_eq!(stats.average_power_uw, 40_000);

    let mut active = Controller::<u8>::new(config(), settings(), Tick(0)).unwrap();
    active
        .medium
        .device_mut()
        .commit(
            Command::Activate {
                bank: Bank(0),
                row: Row(0),
            },
            Tick(0),
        )
        .unwrap();
    active.advance(Tick(1000)).unwrap();
    let stats = active.statistics();
    assert_eq!(stats.activations, 1);
    assert_eq!(stats.active_ticks, 1000);
    assert_eq!(stats.activation_energy_pj, 192);
}

#[test]
fn energy_statistics_use_powerdown_current_while_paused() {
    let mut controller =
        Controller::<u8>::new(config().with_powerdown(true), settings(), Tick(0)).unwrap();
    controller.advance(Tick(0)).unwrap();
    controller
        .admit_read(Tick(1000), PhysicalAddress(0), 8)
        .unwrap()
        .unwrap()
        .commit(TargetRequestId(0), 0);
    controller.advance(Tick(1000)).unwrap();
    let stats = controller.statistics();
    assert_eq!(stats.precharge_ticks, 0);
    assert_eq!(stats.precharge_powerdown_ticks, 1000);
    assert_eq!(stats.background_energy_pj, 30);
    assert_eq!(stats.average_power_uw, 30_000);
}
