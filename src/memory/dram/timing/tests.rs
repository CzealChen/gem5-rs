use super::*;
use crate::address::PhysicalAddress;

fn device() -> Device {
    let config = Config::ddr4_2400_8x8(
        PhysicalAddress(0)..PhysicalAddress(1 << 20),
        1_000_000_000_000,
    )
    .unwrap();
    Device::new(&config)
}

#[test]
fn activate_then_read_respects_trcd_and_reports_data_end() {
    let mut device = device();
    let activate = Command::Activate {
        bank: Bank(0),
        row: Row(0),
    };
    assert_eq!(
        device.commit(activate, Tick(0)),
        Ok(CommandOutcome::Activated)
    );

    let read = Command::Read {
        bank: Bank(0),
        row: Row(0),
    };
    assert_eq!(device.earliest(read, Tick(0)), Ok(Tick(14_160)));
    assert_eq!(
        device.commit(read, Tick(14_159)),
        Err(TimingError::NotYetAllowed {
            earliest: Tick(14_160)
        })
    );
    assert_eq!(device.earliest(read, Tick(0)), Ok(Tick(14_160)));
    assert_eq!(
        device.commit(read, Tick(14_160)),
        Ok(CommandOutcome::ReadReadyAt(Tick(31_652)))
    );
}

#[test]
fn precharge_waits_for_tras() {
    let mut device = device();
    device
        .commit(
            Command::Activate {
                bank: Bank(0),
                row: Row(0),
            },
            Tick(0),
        )
        .unwrap();

    let precharge = Command::Precharge { bank: Bank(0) };
    assert_eq!(device.earliest(precharge, Tick(0)), Ok(Tick(32_000)));
    assert_eq!(
        device.commit(precharge, Tick(31_999)),
        Err(TimingError::NotYetAllowed {
            earliest: Tick(32_000)
        })
    );
    assert_eq!(
        device.commit(precharge, Tick(32_000)),
        Ok(CommandOutcome::Precharged)
    );
}

#[test]
fn activate_after_precharge_waits_for_trp() {
    let mut device = device();
    device
        .commit(
            Command::Activate {
                bank: Bank(0),
                row: Row(0),
            },
            Tick(0),
        )
        .unwrap();
    device
        .commit(Command::Precharge { bank: Bank(0) }, Tick(32_000))
        .unwrap();

    let activate = Command::Activate {
        bank: Bank(0),
        row: Row(1),
    };
    assert_eq!(device.earliest(activate, Tick(0)), Ok(Tick(46_160)));
    assert_eq!(
        device.commit(activate, Tick(46_159)),
        Err(TimingError::NotYetAllowed {
            earliest: Tick(46_160)
        })
    );
    assert_eq!(
        device.commit(activate, Tick(46_160)),
        Ok(CommandOutcome::Activated)
    );
}

#[test]
fn commands_reject_illegal_bank_state_without_mutation() {
    let mut device = device();
    let read = Command::Read {
        bank: Bank(0),
        row: Row(0),
    };
    assert_eq!(
        device.commit(read, Tick(0)),
        Err(TimingError::BankClosed { bank: Bank(0) })
    );

    let activate = Command::Activate {
        bank: Bank(0),
        row: Row(0),
    };
    device.commit(activate, Tick(0)).unwrap();
    assert_eq!(
        device.commit(activate, Tick(0)),
        Err(TimingError::BankOpen {
            bank: Bank(0),
            row: Row(0)
        })
    );

    let precharge = Command::Precharge { bank: Bank(0) };
    assert_eq!(device.earliest(precharge, Tick(0)), Ok(Tick(32_000)));
    assert_eq!(device.earliest(read, Tick(0)), Ok(Tick(14_160)));
}

#[test]
fn overflow_is_reported_before_state_mutation() {
    let mut device = device();
    let activate = Command::Activate {
        bank: Bank(0),
        row: Row(0),
    };
    assert_eq!(
        device.commit(activate, Tick(u64::MAX)),
        Err(TimingError::TickOverflow)
    );
    assert_eq!(device.earliest(activate, Tick(0)), Ok(Tick(0)));
    assert_eq!(
        device.commit(
            Command::Read {
                bank: Bank(0),
                row: Row(0)
            },
            Tick(0)
        ),
        Err(TimingError::BankClosed { bank: Bank(0) })
    );
}

#[test]
fn late_read_defers_precharge_via_trtp() {
    let mut device = device();
    device
        .commit(
            Command::Activate {
                bank: Bank(0),
                row: Row(0),
            },
            Tick(0),
        )
        .unwrap();

    let read = Command::Read {
        bank: Bank(0),
        row: Row(0),
    };
    assert_eq!(
        device.commit(read, Tick(40_000)),
        Ok(CommandOutcome::ReadReadyAt(Tick(57_492)))
    );

    let precharge = Command::Precharge { bank: Bank(0) };
    assert_eq!(device.earliest(precharge, Tick(0)), Ok(Tick(47_500)));
    assert_eq!(
        device.commit(precharge, Tick(47_499)),
        Err(TimingError::NotYetAllowed {
            earliest: Tick(47_500)
        })
    );
    assert_eq!(
        device.commit(precharge, Tick(47_500)),
        Ok(CommandOutcome::Precharged)
    );
}

#[test]
fn write_waits_for_trcd_wr_and_precharge_waits_for_data_end_plus_twr() {
    let mut device = device();
    device
        .commit(
            Command::Activate {
                bank: Bank(0),
                row: Row(0),
            },
            Tick(0),
        )
        .unwrap();

    let write = Command::Write {
        bank: Bank(0),
        row: Row(0),
    };
    assert_eq!(device.earliest(write, Tick(0)), Ok(Tick(14_160)));
    assert_eq!(
        device.commit(write, Tick(14_159)),
        Err(TimingError::NotYetAllowed {
            earliest: Tick(14_160)
        })
    );
    assert_eq!(device.earliest(write, Tick(0)), Ok(Tick(14_160)));
    assert_eq!(
        device.commit(write, Tick(20_000)),
        Ok(CommandOutcome::WriteDataEnd(Tick(37_492)))
    );

    let precharge = Command::Precharge { bank: Bank(0) };
    assert_eq!(device.earliest(precharge, Tick(0)), Ok(Tick(52_492)));
    assert_eq!(
        device.commit(precharge, Tick(52_491)),
        Err(TimingError::NotYetAllowed {
            earliest: Tick(52_492)
        })
    );
    assert_eq!(
        device.commit(precharge, Tick(52_492)),
        Ok(CommandOutcome::Precharged)
    );
}

#[test]
fn read_then_write_same_bank_group_uses_tccd_l_and_rd_to_wr() {
    let mut device = device();
    device
        .commit(
            Command::Activate {
                bank: Bank(0),
                row: Row(0),
            },
            Tick(0),
        )
        .unwrap();
    device
        .commit(
            Command::Activate {
                bank: Bank(4),
                row: Row(0),
            },
            Tick(4_900),
        )
        .unwrap();
    device
        .commit(
            Command::Read {
                bank: Bank(0),
                row: Row(0),
            },
            Tick(20_000),
        )
        .unwrap();

    let write = Command::Write {
        bank: Bank(4),
        row: Row(0),
    };
    assert_eq!(device.earliest(write, Tick(0)), Ok(Tick(25_000)));
    assert_eq!(
        device.commit(write, Tick(24_999)),
        Err(TimingError::NotYetAllowed {
            earliest: Tick(25_000)
        })
    );
    assert_eq!(
        device.commit(write, Tick(25_000)),
        Ok(CommandOutcome::WriteDataEnd(Tick(42_492)))
    );
}

#[test]
fn read_then_write_different_bank_group_uses_read_to_write_delay() {
    let mut device = device();
    device
        .commit(
            Command::Activate {
                bank: Bank(0),
                row: Row(0),
            },
            Tick(0),
        )
        .unwrap();
    device
        .commit(
            Command::Activate {
                bank: Bank(1),
                row: Row(0),
            },
            Tick(3_332),
        )
        .unwrap();
    device
        .commit(
            Command::Read {
                bank: Bank(0),
                row: Row(0),
            },
            Tick(20_000),
        )
        .unwrap();

    let write = Command::Write {
        bank: Bank(1),
        row: Row(0),
    };
    assert_eq!(device.earliest(write, Tick(0)), Ok(Tick(24_998)));
    assert_eq!(
        device.commit(write, Tick(24_997)),
        Err(TimingError::NotYetAllowed {
            earliest: Tick(24_998)
        })
    );
    assert_eq!(
        device.commit(write, Tick(24_998)),
        Ok(CommandOutcome::WriteDataEnd(Tick(42_490)))
    );
}

#[test]
fn write_then_read_same_bank_group_uses_wr_to_rd_same_bg() {
    let mut device = device();
    device
        .commit(
            Command::Activate {
                bank: Bank(0),
                row: Row(0),
            },
            Tick(0),
        )
        .unwrap();
    device
        .commit(
            Command::Activate {
                bank: Bank(4),
                row: Row(0),
            },
            Tick(4_900),
        )
        .unwrap();
    device
        .commit(
            Command::Write {
                bank: Bank(0),
                row: Row(0),
            },
            Tick(20_000),
        )
        .unwrap();

    let read = Command::Read {
        bank: Bank(4),
        row: Row(0),
    };
    assert_eq!(device.earliest(read, Tick(0)), Ok(Tick(42_492)));
    assert_eq!(
        device.commit(read, Tick(42_491)),
        Err(TimingError::NotYetAllowed {
            earliest: Tick(42_492)
        })
    );
    assert_eq!(
        device.commit(read, Tick(42_492)),
        Ok(CommandOutcome::ReadReadyAt(Tick(59_984)))
    );
}

#[test]
fn write_then_read_different_bank_group_uses_write_to_read_delay() {
    let mut device = device();
    device
        .commit(
            Command::Activate {
                bank: Bank(0),
                row: Row(0),
            },
            Tick(0),
        )
        .unwrap();
    device
        .commit(
            Command::Activate {
                bank: Bank(1),
                row: Row(0),
            },
            Tick(3_332),
        )
        .unwrap();
    device
        .commit(
            Command::Write {
                bank: Bank(0),
                row: Row(0),
            },
            Tick(20_000),
        )
        .unwrap();

    let read = Command::Read {
        bank: Bank(1),
        row: Row(0),
    };
    assert_eq!(device.earliest(read, Tick(0)), Ok(Tick(42_492)));
    assert_eq!(
        device.commit(read, Tick(42_491)),
        Err(TimingError::NotYetAllowed {
            earliest: Tick(42_492)
        })
    );
    assert_eq!(
        device.commit(read, Tick(42_492)),
        Ok(CommandOutcome::ReadReadyAt(Tick(59_984)))
    );
}

#[test]
fn activate_preserves_later_bank_timers() {
    let mut device = device();
    device
        .commit(
            Command::Activate {
                bank: Bank(0),
                row: Row(0),
            },
            Tick(0),
        )
        .unwrap();
    device
        .commit(
            Command::Activate {
                bank: Bank(1),
                row: Row(0),
            },
            Tick(3_332),
        )
        .unwrap();
    device
        .commit(
            Command::Write {
                bank: Bank(0),
                row: Row(0),
            },
            Tick(20_000),
        )
        .unwrap();

    device
        .commit(
            Command::Activate {
                bank: Bank(5),
                row: Row(0),
            },
            Tick(20_000),
        )
        .unwrap();

    let read = Command::Read {
        bank: Bank(5),
        row: Row(0),
    };
    assert_eq!(device.earliest(read, Tick(0)), Ok(Tick(42_492)));
    assert_eq!(
        device.commit(read, Tick(42_491)),
        Err(TimingError::NotYetAllowed {
            earliest: Tick(42_492)
        })
    );
    assert_eq!(
        device.commit(read, Tick(42_492)),
        Ok(CommandOutcome::ReadReadyAt(Tick(59_984)))
    );
}

#[test]
fn activate_defers_other_banks_via_trrd_and_trrd_l() {
    let mut device = device();
    device
        .commit(
            Command::Activate {
                bank: Bank(0),
                row: Row(0),
            },
            Tick(0),
        )
        .unwrap();

    let diff_group = Command::Activate {
        bank: Bank(1),
        row: Row(0),
    };
    assert_eq!(device.earliest(diff_group, Tick(0)), Ok(Tick(3_332)));
    assert_eq!(
        device.commit(diff_group, Tick(3_331)),
        Err(TimingError::NotYetAllowed {
            earliest: Tick(3_332)
        })
    );

    let same_group = Command::Activate {
        bank: Bank(4),
        row: Row(0),
    };
    assert_eq!(device.earliest(same_group, Tick(0)), Ok(Tick(4_900)));
    assert_eq!(
        device.commit(same_group, Tick(4_899)),
        Err(TimingError::NotYetAllowed {
            earliest: Tick(4_900)
        })
    );

    assert_eq!(
        device.commit(diff_group, Tick(3_332)),
        Ok(CommandOutcome::Activated)
    );
}

#[test]
fn activation_window_zero_tick_oldest_matches_gem5_sentinel() {
    let mut device = device();
    for (bank, tick) in [(0, 0), (1, 3_332), (2, 6_664), (3, 9_996)] {
        assert_eq!(
            device.commit(
                Command::Activate {
                    bank: Bank(bank),
                    row: Row(0)
                },
                Tick(tick)
            ),
            Ok(CommandOutcome::Activated)
        );
    }

    let fifth = Command::Activate {
        bank: Bank(4),
        row: Row(0),
    };
    assert_eq!(device.earliest(fifth, Tick(0)), Ok(Tick(13_328)));
    assert_eq!(
        device.commit(fifth, Tick(13_327)),
        Err(TimingError::NotYetAllowed {
            earliest: Tick(13_328)
        })
    );
    assert_eq!(
        device.commit(fifth, Tick(13_328)),
        Ok(CommandOutcome::Activated)
    );
}

#[test]
fn explicit_precharge_enforces_tppd_across_banks() {
    let mut device = device();
    device.timing.t_ppd = Tick(5_000);
    device
        .commit(
            Command::Activate {
                bank: Bank(0),
                row: Row(0),
            },
            Tick(0),
        )
        .unwrap();
    device
        .commit(
            Command::Activate {
                bank: Bank(1),
                row: Row(0),
            },
            Tick(3_332),
        )
        .unwrap();
    let first = Command::Precharge { bank: Bank(0) };
    assert_eq!(device.earliest(first, Tick(0)), Ok(Tick(32_000)));
    device.commit(first, Tick(32_000)).unwrap();

    let second = Command::Precharge { bank: Bank(1) };
    assert_eq!(device.earliest(second, Tick(0)), Ok(Tick(37_000)));
    assert_eq!(
        device.commit(second, Tick(36_999)),
        Err(TimingError::NotYetAllowed {
            earliest: Tick(37_000)
        })
    );
    assert_eq!(
        device.earliest(Command::PrechargeAll, Tick(0)),
        Ok(Tick(37_000))
    );
    assert_eq!(
        device.commit(second, Tick(37_000)),
        Ok(CommandOutcome::Precharged)
    );
}
#[test]
fn activation_window_boundary_uses_first_activation_tick() {
    let mut device = device();
    for (bank, tick) in [(0, 1_000), (1, 4_332), (2, 7_664), (3, 10_996)] {
        assert_eq!(
            device.commit(
                Command::Activate {
                    bank: Bank(bank),
                    row: Row(0)
                },
                Tick(tick)
            ),
            Ok(CommandOutcome::Activated)
        );
    }

    let fifth = Command::Activate {
        bank: Bank(4),
        row: Row(0),
    };
    assert_eq!(device.earliest(fifth, Tick(0)), Ok(Tick(22_000)));
    assert_eq!(
        device.commit(fifth, Tick(21_999)),
        Err(TimingError::NotYetAllowed {
            earliest: Tick(22_000)
        })
    );
    assert_eq!(
        device.commit(fifth, Tick(22_000)),
        Ok(CommandOutcome::Activated)
    );
}

#[test]
fn activate_rejects_invalid_row_and_bank_without_mutation() {
    let mut device = device();
    assert_eq!(
        device.commit(
            Command::Activate {
                bank: Bank(0),
                row: Row(65_536)
            },
            Tick(0)
        ),
        Err(TimingError::RowOutOfRange {
            bank: Bank(0),
            row: Row(65_536)
        })
    );
    assert_eq!(
        device.commit(
            Command::Activate {
                bank: Bank(16),
                row: Row(0)
            },
            Tick(0)
        ),
        Err(TimingError::BankOutOfRange { bank: Bank(16) })
    );
    assert_eq!(
        device.commit(
            Command::Read {
                bank: Bank(0),
                row: Row(0)
            },
            Tick(0)
        ),
        Err(TimingError::BankClosed { bank: Bank(0) })
    );
    assert_eq!(
        device.commit(
            Command::Activate {
                bank: Bank(0),
                row: Row(0)
            },
            Tick(0)
        ),
        Ok(CommandOutcome::Activated)
    );
}

#[test]
fn activate_overflow_leaves_banks_and_activation_window_unchanged() {
    let mut device = device();
    for (bank, tick) in [(0, 0), (1, 3_332), (2, 6_664), (3, 9_996)] {
        device
            .commit(
                Command::Activate {
                    bank: Bank(bank),
                    row: Row(0),
                },
                Tick(tick),
            )
            .unwrap();
    }

    let fifth = Command::Activate {
        bank: Bank(4),
        row: Row(0),
    };
    assert_eq!(
        device.commit(fifth, Tick(u64::MAX)),
        Err(TimingError::TickOverflow)
    );
    assert_eq!(device.earliest(fifth, Tick(0)), Ok(Tick(13_328)));

    let sixth = Command::Activate {
        bank: Bank(5),
        row: Row(0),
    };
    assert_eq!(device.earliest(sixth, Tick(0)), Ok(Tick(13_328)));
    assert_eq!(
        device.commit(fifth, Tick(13_328)),
        Ok(CommandOutcome::Activated)
    );
    assert_eq!(device.earliest(sixth, Tick(0)), Ok(Tick(24_332)));
}

#[test]
fn read_overflow_leaves_bank_timers_unchanged() {
    let mut device = device();
    device
        .commit(
            Command::Activate {
                bank: Bank(0),
                row: Row(0),
            },
            Tick(0),
        )
        .unwrap();
    device
        .commit(
            Command::Read {
                bank: Bank(0),
                row: Row(0),
            },
            Tick(14_160),
        )
        .unwrap();

    let read = Command::Read {
        bank: Bank(0),
        row: Row(0),
    };
    assert_eq!(device.earliest(read, Tick(0)), Ok(Tick(19_160)));
    assert_eq!(
        device.commit(read, Tick(u64::MAX)),
        Err(TimingError::TickOverflow)
    );
    assert_eq!(device.earliest(read, Tick(0)), Ok(Tick(19_160)));
    assert_eq!(
        device.earliest(Command::Precharge { bank: Bank(0) }, Tick(0)),
        Ok(Tick(32_000))
    );
    assert_eq!(
        device.commit(read, Tick(19_160)),
        Ok(CommandOutcome::ReadReadyAt(Tick(36_652)))
    );
}

#[test]
fn command_window_admits_twelve_commands_then_shifts_to_next_window() {
    let mut device = device();
    for bank in 0..16u32 {
        assert_eq!(
            device.commit(
                Command::Activate {
                    bank: Bank(bank),
                    row: Row(0)
                },
                Tick(u64::from(bank) * 21_000)
            ),
            Ok(CommandOutcome::Activated)
        );
    }

    for bank in 0..12u32 {
        assert_eq!(
            device.commit(Command::Precharge { bank: Bank(bank) }, Tick(400_000)),
            Ok(CommandOutcome::Precharged)
        );
    }

    let thirteenth = Command::Precharge { bank: Bank(12) };
    assert_eq!(
        device.earliest(thirteenth, Tick(400_000)),
        Ok(Tick(410_000))
    );
    assert_eq!(
        device.commit(thirteenth, Tick(409_999)),
        Err(TimingError::NotYetAllowed {
            earliest: Tick(410_000)
        })
    );
    assert_eq!(
        device.commit(thirteenth, Tick(410_000)),
        Ok(CommandOutcome::Precharged)
    );

    let fourteenth = Command::Precharge { bank: Bank(13) };
    assert_eq!(
        device.earliest(fourteenth, Tick(400_000)),
        Ok(Tick(410_000))
    );
}

#[test]
fn command_window_reservations_are_per_window_not_globally_monotonic() {
    let mut device = device();
    device
        .commit(
            Command::Activate {
                bank: Bank(0),
                row: Row(0),
            },
            Tick(0),
        )
        .unwrap();
    device
        .commit(
            Command::Read {
                bank: Bank(0),
                row: Row(0),
            },
            Tick(100_000),
        )
        .unwrap();

    let earlier_activate = Command::Activate {
        bank: Bank(1),
        row: Row(0),
    };
    assert_eq!(
        device.earliest(earlier_activate, Tick(20_000)),
        Ok(Tick(20_000))
    );
    assert_eq!(
        device.commit(earlier_activate, Tick(20_000)),
        Ok(CommandOutcome::Activated)
    );
}

#[test]
fn advance_rejects_commits_before_the_actual_time_floor() {
    let mut device = device();
    device
        .commit(
            Command::Activate {
                bank: Bank(0),
                row: Row(0),
            },
            Tick(0),
        )
        .unwrap();
    device.advance(Tick(100_000));

    let read = Command::Read {
        bank: Bank(0),
        row: Row(0),
    };
    assert_eq!(device.earliest(read, Tick(50_000)), Ok(Tick(100_000)));
    assert_eq!(
        device.commit(read, Tick(99_999)),
        Err(TimingError::NotYetAllowed {
            earliest: Tick(100_000)
        })
    );
    assert_eq!(
        device.commit(read, Tick(100_000)),
        Ok(CommandOutcome::ReadReadyAt(Tick(117_492)))
    );
}

#[test]
fn advance_keeps_future_command_window_reservations() {
    let mut device = device();
    for bank in 0..16u32 {
        device
            .commit(
                Command::Activate {
                    bank: Bank(bank),
                    row: Row(0),
                },
                Tick(u64::from(bank) * 21_000),
            )
            .unwrap();
    }
    for bank in 0..12u32 {
        device
            .commit(Command::Precharge { bank: Bank(bank) }, Tick(500_000))
            .unwrap();
    }
    device.advance(Tick(400_000));

    let thirteenth = Command::Precharge { bank: Bank(12) };
    assert_eq!(
        device.earliest(thirteenth, Tick(500_000)),
        Ok(Tick(510_000))
    );
}

#[test]
fn read_after_read_same_bank_group_waits_tccd_l() {
    let mut device = device();
    device
        .commit(
            Command::Activate {
                bank: Bank(0),
                row: Row(0),
            },
            Tick(0),
        )
        .unwrap();
    device
        .commit(
            Command::Activate {
                bank: Bank(4),
                row: Row(0),
            },
            Tick(4_900),
        )
        .unwrap();
    device
        .commit(
            Command::Read {
                bank: Bank(0),
                row: Row(0),
            },
            Tick(20_000),
        )
        .unwrap();

    let read = Command::Read {
        bank: Bank(4),
        row: Row(0),
    };
    assert_eq!(device.earliest(read, Tick(0)), Ok(Tick(25_000)));
    assert_eq!(
        device.commit(read, Tick(24_999)),
        Err(TimingError::NotYetAllowed {
            earliest: Tick(25_000)
        })
    );
    assert_eq!(
        device.commit(read, Tick(25_000)),
        Ok(CommandOutcome::ReadReadyAt(Tick(42_492)))
    );
}

#[test]
fn read_after_read_different_bank_group_waits_tburst_min() {
    let mut device = device();
    device
        .commit(
            Command::Activate {
                bank: Bank(0),
                row: Row(0),
            },
            Tick(0),
        )
        .unwrap();
    device
        .commit(
            Command::Activate {
                bank: Bank(1),
                row: Row(0),
            },
            Tick(3_332),
        )
        .unwrap();
    device
        .commit(
            Command::Read {
                bank: Bank(0),
                row: Row(0),
            },
            Tick(20_000),
        )
        .unwrap();

    let read = Command::Read {
        bank: Bank(1),
        row: Row(0),
    };
    assert_eq!(device.earliest(read, Tick(0)), Ok(Tick(23_332)));
    assert_eq!(
        device.commit(read, Tick(23_331)),
        Err(TimingError::NotYetAllowed {
            earliest: Tick(23_332)
        })
    );
    assert_eq!(
        device.commit(read, Tick(23_332)),
        Ok(CommandOutcome::ReadReadyAt(Tick(40_824)))
    );
}

#[test]
fn write_after_write_same_bank_group_waits_tccd_l_wr() {
    let mut device = device();
    device
        .commit(
            Command::Activate {
                bank: Bank(0),
                row: Row(0),
            },
            Tick(0),
        )
        .unwrap();
    device
        .commit(
            Command::Activate {
                bank: Bank(4),
                row: Row(0),
            },
            Tick(4_900),
        )
        .unwrap();
    device
        .commit(
            Command::Write {
                bank: Bank(0),
                row: Row(0),
            },
            Tick(20_000),
        )
        .unwrap();

    let write = Command::Write {
        bank: Bank(4),
        row: Row(0),
    };
    assert_eq!(device.earliest(write, Tick(0)), Ok(Tick(25_000)));
    assert_eq!(
        device.commit(write, Tick(24_999)),
        Err(TimingError::NotYetAllowed {
            earliest: Tick(25_000)
        })
    );
    assert_eq!(
        device.commit(write, Tick(25_000)),
        Ok(CommandOutcome::WriteDataEnd(Tick(42_492)))
    );
}

#[test]
fn write_after_write_different_bank_group_waits_tburst_min() {
    let mut device = device();
    device
        .commit(
            Command::Activate {
                bank: Bank(0),
                row: Row(0),
            },
            Tick(0),
        )
        .unwrap();
    device
        .commit(
            Command::Activate {
                bank: Bank(1),
                row: Row(0),
            },
            Tick(3_332),
        )
        .unwrap();
    device
        .commit(
            Command::Write {
                bank: Bank(0),
                row: Row(0),
            },
            Tick(20_000),
        )
        .unwrap();

    let write = Command::Write {
        bank: Bank(1),
        row: Row(0),
    };
    assert_eq!(device.earliest(write, Tick(0)), Ok(Tick(23_332)));
    assert_eq!(
        device.commit(write, Tick(23_331)),
        Err(TimingError::NotYetAllowed {
            earliest: Tick(23_332)
        })
    );
    assert_eq!(
        device.commit(write, Tick(23_332)),
        Ok(CommandOutcome::WriteDataEnd(Tick(40_824)))
    );
}

#[test]
fn precharge_all_waits_for_tras_and_reports_trp_completion() {
    let mut device = device();
    device
        .commit(
            Command::Activate {
                bank: Bank(0),
                row: Row(0),
            },
            Tick(0),
        )
        .unwrap();

    let precharge_all = Command::PrechargeAll;
    assert_eq!(device.earliest(precharge_all, Tick(0)), Ok(Tick(32_000)));
    assert_eq!(
        device.commit(precharge_all, Tick(31_999)),
        Err(TimingError::NotYetAllowed {
            earliest: Tick(32_000)
        })
    );
    assert_eq!(device.earliest(precharge_all, Tick(0)), Ok(Tick(32_000)));
    assert_eq!(
        device.commit(precharge_all, Tick(32_000)),
        Ok(CommandOutcome::PrechargeAllDone(Tick(46_160)))
    );
}

#[test]
fn precharge_all_closes_every_bank() {
    let mut device = device();
    device
        .commit(
            Command::Activate {
                bank: Bank(0),
                row: Row(0),
            },
            Tick(0),
        )
        .unwrap();
    device
        .commit(
            Command::Activate {
                bank: Bank(1),
                row: Row(0),
            },
            Tick(3_332),
        )
        .unwrap();

    assert_eq!(
        device.commit(Command::PrechargeAll, Tick(35_332)),
        Ok(CommandOutcome::PrechargeAllDone(Tick(49_492)))
    );

    let reopen_zero = Command::Activate {
        bank: Bank(0),
        row: Row(1),
    };
    let reopen_one = Command::Activate {
        bank: Bank(1),
        row: Row(1),
    };
    assert_eq!(device.earliest(reopen_zero, Tick(0)), Ok(Tick(49_492)));
    assert_eq!(device.earliest(reopen_one, Tick(0)), Ok(Tick(49_492)));
    assert_eq!(
        device.commit(reopen_zero, Tick(49_491)),
        Err(TimingError::NotYetAllowed {
            earliest: Tick(49_492)
        })
    );
    assert_eq!(
        device.commit(reopen_zero, Tick(49_492)),
        Ok(CommandOutcome::Activated)
    );
}

#[test]
fn refresh_waits_for_precharge_all_completion() {
    let mut device = device();
    device
        .commit(
            Command::Activate {
                bank: Bank(0),
                row: Row(0),
            },
            Tick(0),
        )
        .unwrap();
    device.commit(Command::PrechargeAll, Tick(32_000)).unwrap();

    assert_eq!(device.earliest(Command::Refresh, Tick(0)), Ok(Tick(46_160)));
    assert_eq!(
        device.commit(Command::Refresh, Tick(46_159)),
        Err(TimingError::NotYetAllowed {
            earliest: Tick(46_160)
        })
    );
    assert_eq!(
        device.commit(Command::Refresh, Tick(46_160)),
        Ok(CommandOutcome::RefreshedUntil(Tick(396_160)))
    );
}

#[test]
fn refresh_blocks_activation_until_trfc_completes() {
    let mut device = device();
    device
        .commit(
            Command::Activate {
                bank: Bank(0),
                row: Row(0),
            },
            Tick(0),
        )
        .unwrap();
    device.commit(Command::PrechargeAll, Tick(32_000)).unwrap();
    device.commit(Command::Refresh, Tick(46_160)).unwrap();

    let activate = Command::Activate {
        bank: Bank(0),
        row: Row(0),
    };
    assert_eq!(device.earliest(activate, Tick(0)), Ok(Tick(396_160)));
    assert_eq!(
        device.commit(activate, Tick(396_159)),
        Err(TimingError::NotYetAllowed {
            earliest: Tick(396_160)
        })
    );
    assert_eq!(
        device.commit(activate, Tick(396_160)),
        Ok(CommandOutcome::Activated)
    );
}

#[test]
fn refresh_on_closed_banks_uses_the_caller_bound() {
    let mut device = device();
    assert_eq!(device.earliest(Command::Refresh, Tick(0)), Ok(Tick(0)));
    assert_eq!(
        device.commit(Command::Refresh, Tick(0)),
        Ok(CommandOutcome::RefreshedUntil(Tick(350_000)))
    );
    assert_eq!(
        device.earliest(Command::Refresh, Tick(0)),
        Ok(Tick(350_000))
    );
    assert_eq!(
        device.commit(Command::Refresh, Tick(349_999)),
        Err(TimingError::NotYetAllowed {
            earliest: Tick(350_000)
        })
    );
}

#[test]
fn refresh_waits_for_a_prior_single_precharge_completion() {
    let mut device = device();
    device
        .commit(
            Command::Activate {
                bank: Bank(0),
                row: Row(0),
            },
            Tick(0),
        )
        .unwrap();
    device
        .commit(Command::Precharge { bank: Bank(0) }, Tick(400_000))
        .unwrap();

    assert_eq!(
        device.earliest(Command::Refresh, Tick(400_000)),
        Ok(Tick(414_160))
    );
    assert_eq!(
        device.commit(Command::Refresh, Tick(400_000)),
        Err(TimingError::NotYetAllowed {
            earliest: Tick(414_160)
        })
    );
    assert_eq!(
        device.commit(Command::Refresh, Tick(414_160)),
        Ok(CommandOutcome::RefreshedUntil(Tick(764_160)))
    );
}

#[test]
fn refresh_rejects_open_banks_without_mutation() {
    let mut device = device();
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
        device.earliest(Command::Refresh, Tick(0)),
        Err(TimingError::BankOpen {
            bank: Bank(0),
            row: Row(0)
        })
    );
    assert_eq!(
        device.commit(Command::Refresh, Tick(0)),
        Err(TimingError::BankOpen {
            bank: Bank(0),
            row: Row(0)
        })
    );
    assert_eq!(
        device.earliest(Command::Refresh, Tick(0)),
        Err(TimingError::BankOpen {
            bank: Bank(0),
            row: Row(0)
        })
    );

    assert_eq!(
        device.commit(Command::Precharge { bank: Bank(0) }, Tick(32_000)),
        Ok(CommandOutcome::Precharged)
    );
    assert_eq!(
        device.commit(Command::Refresh, Tick(46_160)),
        Ok(CommandOutcome::RefreshedUntil(Tick(396_160)))
    );
}

#[test]
fn refresh_waits_for_a_late_read_and_precharge_all() {
    let mut device = device();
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
        device.commit(
            Command::Read {
                bank: Bank(0),
                row: Row(0)
            },
            Tick(40_000)
        ),
        Ok(CommandOutcome::ReadReadyAt(Tick(57_492)))
    );
    assert_eq!(
        device.commit(Command::PrechargeAll, Tick(47_500)),
        Ok(CommandOutcome::PrechargeAllDone(Tick(61_660)))
    );

    assert_eq!(device.earliest(Command::Refresh, Tick(0)), Ok(Tick(61_660)));
    assert_eq!(
        device.commit(Command::Refresh, Tick(57_491)),
        Err(TimingError::NotYetAllowed {
            earliest: Tick(61_660)
        })
    );
    assert_eq!(
        device.commit(Command::Refresh, Tick(61_660)),
        Ok(CommandOutcome::RefreshedUntil(Tick(411_660)))
    );
}

#[test]
fn precharge_all_waits_for_write_recovery() {
    let mut device = device();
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
        device.commit(
            Command::Write {
                bank: Bank(0),
                row: Row(0)
            },
            Tick(14_160)
        ),
        Ok(CommandOutcome::WriteDataEnd(Tick(31_652)))
    );

    assert_eq!(
        device.earliest(Command::PrechargeAll, Tick(0)),
        Ok(Tick(46_652))
    );
    assert_eq!(
        device.commit(Command::PrechargeAll, Tick(46_651)),
        Err(TimingError::NotYetAllowed {
            earliest: Tick(46_652)
        })
    );
    assert_eq!(
        device.commit(Command::PrechargeAll, Tick(46_652)),
        Ok(CommandOutcome::PrechargeAllDone(Tick(60_812)))
    );
}

#[test]
fn precharge_all_bypasses_the_command_window() {
    let mut device = device();
    for bank in 0..16u32 {
        device
            .commit(
                Command::Activate {
                    bank: Bank(bank),
                    row: Row(0),
                },
                Tick(u64::from(bank) * 21_000),
            )
            .unwrap();
    }
    for bank in 0..12u32 {
        device
            .commit(Command::Precharge { bank: Bank(bank) }, Tick(400_000))
            .unwrap();
    }

    assert_eq!(
        device.earliest(Command::PrechargeAll, Tick(400_000)),
        Ok(Tick(400_000))
    );
    assert_eq!(
        device.commit(Command::PrechargeAll, Tick(400_000)),
        Ok(CommandOutcome::PrechargeAllDone(Tick(414_160)))
    );
    assert_eq!(
        device.earliest(Command::Refresh, Tick(0)),
        Ok(Tick(414_160))
    );
    assert_eq!(
        device.commit(Command::Refresh, Tick(414_160)),
        Ok(CommandOutcome::RefreshedUntil(Tick(764_160)))
    );
}

#[test]
fn precharge_all_overflow_leaves_bank_state_unchanged() {
    let mut device = device();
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
        device.commit(Command::PrechargeAll, Tick(u64::MAX)),
        Err(TimingError::TickOverflow)
    );
    assert_eq!(
        device.earliest(Command::PrechargeAll, Tick(0)),
        Ok(Tick(32_000))
    );
    assert_eq!(
        device.commit(Command::Precharge { bank: Bank(0) }, Tick(32_000)),
        Ok(CommandOutcome::Precharged)
    );
}

#[test]
fn refresh_overflow_leaves_refresh_state_unchanged() {
    let mut device = device();
    assert_eq!(
        device.commit(Command::Refresh, Tick(u64::MAX)),
        Err(TimingError::TickOverflow)
    );
    assert_eq!(device.earliest(Command::Refresh, Tick(0)), Ok(Tick(0)));
    assert_eq!(
        device.commit(Command::Refresh, Tick(0)),
        Ok(CommandOutcome::RefreshedUntil(Tick(350_000)))
    );
}

#[test]
fn prepare_refresh_on_closed_banks_plans_refresh_and_commit_advances_legality() {
    let mut device = device();
    let refresh = Command::Refresh;

    let plan = device.prepare_refresh(Tick(0)).unwrap();
    assert_eq!(
        plan.commands().collect::<Vec<PreparedCommand>>(),
        vec![PreparedCommand {
            command: refresh,
            issue_at: Tick(0),
        }]
    );
    assert_eq!(plan.completion_at(), Tick(350_000));
    drop(plan);

    assert_eq!(device.earliest(refresh, Tick(0)), Ok(Tick(0)));

    let plan = device.prepare_refresh(Tick(0)).unwrap();
    plan.commit();
    assert_eq!(device.earliest(refresh, Tick(0)), Ok(Tick(350_000)));
}

#[test]
fn prepare_refresh_on_open_bank_plans_precharge_all_then_refresh() {
    let mut device = device();
    device
        .commit(
            Command::Activate {
                bank: Bank(0),
                row: Row(0),
            },
            Tick(0),
        )
        .unwrap();
    let burst = Burst {
        bank: Bank(0),
        row: Row(0),
        direction: Direction::Read,
    };

    let plan = device.prepare_refresh(Tick(40_000)).unwrap();
    assert_eq!(
        plan.commands().collect::<Vec<PreparedCommand>>(),
        vec![
            PreparedCommand {
                command: Command::PrechargeAll,
                issue_at: Tick(40_000),
            },
            PreparedCommand {
                command: Command::Refresh,
                issue_at: Tick(54_160),
            },
        ]
    );
    assert_eq!(plan.completion_at(), Tick(404_160));
    drop(plan);

    assert!(device.row_hit_at(burst).unwrap().is_some());
    assert_eq!(
        device.earliest(Command::Refresh, Tick(40_000)),
        Err(TimingError::BankOpen {
            bank: Bank(0),
            row: Row(0),
        })
    );

    let plan = device.prepare_refresh(Tick(40_000)).unwrap();
    plan.commit();
    assert_eq!(
        device.earliest(Command::Refresh, Tick(40_000)),
        Ok(Tick(404_160))
    );
    assert_eq!(
        device.earliest(
            Command::Activate {
                bank: Bank(0),
                row: Row(1),
            },
            Tick(0)
        ),
        Ok(Tick(404_160))
    );
}

#[test]
fn prepare_refresh_overflow_after_precharge_leaves_device_open() {
    let mut device = device();
    device
        .commit(
            Command::Activate {
                bank: Bank(0),
                row: Row(0),
            },
            Tick(0),
        )
        .unwrap();
    let burst = Burst {
        bank: Bank(0),
        row: Row(0),
        direction: Direction::Read,
    };
    let tick = Tick(u64::MAX - 350_000);
    let before = device.row_hit_at(burst).unwrap();
    assert!(before.is_some());
    let before_preparation = device.bank_preparation(burst, tick, tick).unwrap();

    assert_eq!(
        device.prepare_refresh(tick).err(),
        Some(TimingError::TickOverflow)
    );

    assert_eq!(
        device.bank_preparation(burst, tick, tick).unwrap(),
        before_preparation
    );
    assert_eq!(device.row_hit_at(burst).unwrap(), before);
    assert_eq!(
        device.earliest(Command::Refresh, tick),
        Err(TimingError::BankOpen {
            bank: Bank(0),
            row: Row(0),
        })
    );
}

#[test]
fn prepare_selected_read_plans_activate_then_read_without_mutating_device() {
    let mut device = device();
    let burst = Burst {
        bank: Bank(0),
        row: Row(0),
        direction: Direction::Read,
    };
    let read = Command::Read {
        bank: Bank(0),
        row: Row(0),
    };

    let plan = device.prepare_burst(burst, Tick(0), Tick(28_320)).unwrap();
    assert_eq!(
        plan.commands().collect::<Vec<PreparedCommand>>(),
        vec![
            PreparedCommand {
                command: Command::Activate {
                    bank: Bank(0),
                    row: Row(0),
                },
                issue_at: Tick(0),
            },
            PreparedCommand {
                command: Command::Read {
                    bank: Bank(0),
                    row: Row(0),
                },
                issue_at: Tick(28_320),
            },
        ]
    );
    assert_eq!(plan.completion_at(), Tick(45_812));
    drop(plan);

    assert_eq!(
        device.earliest(read, Tick(0)),
        Err(TimingError::BankClosed { bank: Bank(0) })
    );

    let plan = device.prepare_burst(burst, Tick(0), Tick(28_320)).unwrap();
    plan.commit();
    assert_eq!(device.earliest(read, Tick(0)), Ok(Tick(33_320)));
}

#[test]
fn prepare_selected_write_to_conflicting_row_precharges_then_activates_and_writes() {
    let mut device = device();
    device
        .commit(
            Command::Activate {
                bank: Bank(0),
                row: Row(0),
            },
            Tick(0),
        )
        .unwrap();
    device
        .commit(
            Command::Read {
                bank: Bank(0),
                row: Row(0),
            },
            Tick(20_000),
        )
        .unwrap();

    let burst = Burst {
        bank: Bank(0),
        row: Row(1),
        direction: Direction::Write,
    };
    let plan = device
        .prepare_burst(burst, Tick(30_000), Tick(30_000))
        .unwrap();
    assert_eq!(
        plan.commands().collect::<Vec<PreparedCommand>>(),
        vec![
            PreparedCommand {
                command: Command::Precharge { bank: Bank(0) },
                issue_at: Tick(32_000),
            },
            PreparedCommand {
                command: Command::Activate {
                    bank: Bank(0),
                    row: Row(1),
                },
                issue_at: Tick(46_160),
            },
            PreparedCommand {
                command: Command::Write {
                    bank: Bank(0),
                    row: Row(1),
                },
                issue_at: Tick(60_320),
            },
        ]
    );
    assert_eq!(plan.completion_at(), Tick(77_812));
    plan.commit();

    assert_eq!(
        device.earliest(Command::Precharge { bank: Bank(0) }, Tick(0)),
        Ok(Tick(92_812))
    );
    assert_eq!(
        device.earliest(
            Command::Read {
                bank: Bank(0),
                row: Row(1),
            },
            Tick(0)
        ),
        Ok(Tick(82_812))
    );
    assert_eq!(
        device.earliest(
            Command::Read {
                bank: Bank(0),
                row: Row(0),
            },
            Tick(0)
        ),
        Err(TimingError::RowMismatch {
            bank: Bank(0),
            open: Row(1),
            requested: Row(0),
        })
    );
}

#[test]
fn close_page_policy_plans_trailing_precharge_and_closes_the_row() {
    let config = Config::ddr4_2400_8x8(
        PhysicalAddress(0)..PhysicalAddress(1 << 20),
        1_000_000_000_000,
    )
    .unwrap()
    .with_page_policy(PagePolicy::Close, 0);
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
    let read = Burst {
        bank: Bank(0),
        row: Row(0),
        direction: Direction::Read,
    };
    assert!(device.auto_precharge_after(read, false, false).unwrap());
    let plan = device
        .prepare_burst_with(read, Tick(20_000), Tick(20_000), true)
        .unwrap();
    assert_eq!(
        plan.commands().collect::<Vec<_>>(),
        vec![
            PreparedCommand {
                command: Command::Read {
                    bank: Bank(0),
                    row: Row(0),
                },
                issue_at: Tick(20_000),
            },
            PreparedCommand {
                command: Command::Precharge { bank: Bank(0) },
                issue_at: Tick(32_000),
            },
        ]
    );
    assert_eq!(plan.completion_at(), Tick(37_492));
    plan.commit();
    assert_eq!(
        device.earliest(
            Command::Activate {
                bank: Bank(0),
                row: Row(1),
            },
            Tick(0),
        ),
        Ok(Tick(46_160))
    );
}

#[test]
fn max_accesses_per_row_and_adaptive_policies_select_auto_precharge() {
    let config = Config::ddr4_2400_8x8(
        PhysicalAddress(0)..PhysicalAddress(1 << 20),
        1_000_000_000_000,
    )
    .unwrap();
    let read = Burst {
        bank: Bank(0),
        row: Row(0),
        direction: Direction::Read,
    };
    let mut limited = Device::new(&config.clone().with_page_policy(PagePolicy::Open, 2));
    limited
        .commit(
            Command::Activate {
                bank: Bank(0),
                row: Row(0),
            },
            Tick(0),
        )
        .unwrap();
    assert!(!limited.auto_precharge_after(read, false, false).unwrap());
    limited
        .commit(
            Command::Read {
                bank: Bank(0),
                row: Row(0),
            },
            Tick(16_000),
        )
        .unwrap();
    assert!(limited.auto_precharge_after(read, false, false).unwrap());

    let mut open_adaptive =
        Device::new(&config.clone().with_page_policy(PagePolicy::OpenAdaptive, 0));
    open_adaptive
        .commit(
            Command::Activate {
                bank: Bank(0),
                row: Row(0),
            },
            Tick(0),
        )
        .unwrap();
    assert!(
        !open_adaptive
            .auto_precharge_after(read, false, false)
            .unwrap()
    );
    assert!(
        open_adaptive
            .auto_precharge_after(read, false, true)
            .unwrap()
    );
    assert!(
        !open_adaptive
            .auto_precharge_after(read, true, true)
            .unwrap()
    );

    let mut close_adaptive = Device::new(&config.with_page_policy(PagePolicy::CloseAdaptive, 0));
    close_adaptive
        .commit(
            Command::Activate {
                bank: Bank(0),
                row: Row(0),
            },
            Tick(0),
        )
        .unwrap();
    assert!(
        !close_adaptive
            .auto_precharge_after(read, true, false)
            .unwrap()
    );
    assert!(
        close_adaptive
            .auto_precharge_after(read, false, false)
            .unwrap()
    );
}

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
        .prepare_refresh_rank(Tick(0), crate::memory::dram::Rank(1))
        .unwrap();
    assert_eq!(
        plan.commands().collect::<Vec<_>>(),
        vec![
            PreparedCommand {
                command: Command::PrechargeAllRank {
                    rank: crate::memory::dram::Rank(1),
                },
                issue_at: Tick(32_000),
            },
            PreparedCommand {
                command: Command::RefreshRank {
                    rank: crate::memory::dram::Rank(1),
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
