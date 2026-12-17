use super::*;

#[test]
fn two_cycle_activate_reserves_two_command_window_slots() {
    let config = Config::from_preset(
        crate::memory::dram::Preset::HBM_2000_4H_1x64,
        PhysicalAddress(0)..PhysicalAddress(1 << 20),
        1_000_000_000_000,
    )
    .unwrap();
    let mut device = Device::new(&config);
    device
        .commit(
            Command::Activate {
                bank: Bank(0),
                row: Row(0),
            },
            Tick(0),
        )
        .unwrap();
    assert_eq!(device.command_windows[0].get(&Tick(0)), Some(&2));
}

#[test]
fn zero_bank_group_hbm_uses_non_group_timing() {
    let config = Config::from_preset(
        crate::memory::dram::Preset::HBM_1000_4H_1x128,
        PhysicalAddress(0)..PhysicalAddress(1 << 20),
        1_000_000_000_000,
    )
    .unwrap();
    let mut device = Device::new(&config);
    device
        .commit(
            Command::Activate {
                bank: Bank(0),
                row: Row(0),
            },
            Tick(0),
        )
        .unwrap();
    assert_eq!(
        device.earliest(
            Command::Activate {
                bank: Bank(1),
                row: Row(0),
            },
            Tick(0),
        ),
        Ok(Tick(4000))
    );
    device
        .commit(
            Command::Activate {
                bank: Bank(1),
                row: Row(0),
            },
            Tick(4000),
        )
        .unwrap();
    device
        .commit(
            Command::Read {
                bank: Bank(0),
                row: Row(0),
            },
            Tick(15_000),
        )
        .unwrap();
    assert_eq!(
        device.earliest(
            Command::Read {
                bank: Bank(1),
                row: Row(0),
            },
            Tick(0),
        ),
        Ok(Tick(19_000))
    );
}

#[test]
fn ranks_track_rrd_windows_and_rank_to_rank_column_delays() {
    let config = Config::ddr4_2400_8x8(
        PhysicalAddress(0)..PhysicalAddress(1 << 20),
        1_000_000_000_000,
    )
    .unwrap()
    .with_ranks(2)
    .unwrap();
    let mut device = Device::new(&config);
    for bank in [0, 16] {
        device
            .commit(
                Command::Activate {
                    bank: Bank(bank),
                    row: Row(0),
                },
                Tick(0),
            )
            .unwrap();
    }
    for bank in [1, 17] {
        assert_eq!(
            device.earliest(
                Command::Activate {
                    bank: Bank(bank),
                    row: Row(0),
                },
                Tick(0),
            ),
            Ok(Tick(3_332))
        );
    }
    device
        .commit(
            Command::Read {
                bank: Bank(0),
                row: Row(0),
            },
            Tick(14_160),
        )
        .unwrap();
    assert_eq!(
        device.earliest(
            Command::Read {
                bank: Bank(16),
                row: Row(0),
            },
            Tick(0),
        ),
        Ok(Tick(19_158))
    );

    let plan = device
        .prepare_refresh_rank(Tick(0), crate::memory::dram::RankSlot(1))
        .unwrap();
    assert_eq!(
        plan.commands().collect::<Vec<_>>(),
        vec![
            PreparedCommand {
                command: Command::PrechargeAll {
                    rank: crate::memory::dram::RankSlot(1),
                },
                issue_at: Tick(32_000),
            },
            PreparedCommand {
                command: Command::Refresh {
                    rank: crate::memory::dram::RankSlot(1),
                },
                issue_at: Tick(46_160),
            },
        ]
    );
}

#[test]
fn channels_use_independent_command_windows_and_bank_timing() {
    let config = Config::ddr4_2400_8x8(
        PhysicalAddress(0)..PhysicalAddress(1 << 20),
        1_000_000_000_000,
    )
    .unwrap()
    .with_channels(2)
    .unwrap();
    let mut device = Device::new(&config);
    for bank in [0, 16] {
        device
            .commit(
                Command::Activate {
                    bank: Bank(bank),
                    row: Row(0),
                },
                Tick(0),
            )
            .unwrap();
    }
    assert_eq!(device.command_windows[0].get(&Tick(0)), Some(&1));
    assert_eq!(device.command_windows[1].get(&Tick(0)), Some(&1));
    device
        .commit(
            Command::Read {
                bank: Bank(0),
                row: Row(0),
            },
            Tick(14_160),
        )
        .unwrap();
    assert_eq!(
        device.earliest(
            Command::Read {
                bank: Bank(16),
                row: Row(0),
            },
            Tick(0),
        ),
        Ok(Tick(14_160))
    );
}
