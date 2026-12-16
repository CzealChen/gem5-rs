use super::*;
use crate::address::PhysicalAddress;
use crate::clock::Tick;
use crate::memory::dram::timing::{Burst, Command, Direction, PreparedCommand, TimingError};
use crate::memory::dram::{Bank, Config, PagePolicy, Preset, Row};
use crate::memory::{ResponseResult, TargetRequestId};
use std::num::NonZeroUsize;

mod capacity;
mod lifecycle;
mod refresh;

fn config() -> Config {
    Config::ddr4_2400_8x8(
        PhysicalAddress(0)..PhysicalAddress(1 << 20),
        1_000_000_000_000,
    )
    .unwrap()
}

fn settings() -> ControllerSettings {
    ControllerSettings {
        read_buffer: NonZeroUsize::new(4).unwrap(),
        write_buffer: NonZeroUsize::new(4).unwrap(),
        write_low_threshold: NonZeroUsize::new(2).unwrap(),
        write_high_threshold: NonZeroUsize::new(3).unwrap(),
        min_reads_per_switch: 1,
        min_writes_per_switch: 2,
        max_parent_requests: NonZeroUsize::new(4).unwrap(),
        scheduler: Default::default(),
        frontend_latency: Tick(10_000),
        backend_latency: Tick(10_000),
    }
}

#[test]
fn fcfs_controller_policy_keeps_the_oldest_read_instead_of_a_row_hit() {
    let mut controller = Controller::<u8>::new(config(), settings(), Tick(0)).unwrap();
    controller
        .admit_read(Tick(0), PhysicalAddress(0), 8)
        .unwrap()
        .unwrap()
        .commit(TargetRequestId(0), 0);
    controller.advance(Tick(70_000)).unwrap();

    let mut fcfs = Controller::<u8>::new(
        config(),
        ControllerSettings {
            scheduler: SchedulerPolicy::Fcfs,
            ..settings()
        },
        Tick(0),
    )
    .unwrap();
    fcfs.admit_read(Tick(0), PhysicalAddress(0), 8)
        .unwrap()
        .unwrap()
        .commit(TargetRequestId(0), 0);
    fcfs.advance(Tick(70_000)).unwrap();

    fcfs.admit_read(Tick(1_000_000), PhysicalAddress(0x20000), 8)
        .unwrap()
        .unwrap()
        .commit(TargetRequestId(1), 0);
    fcfs.admit_read(Tick(1_000_000), PhysicalAddress(0), 8)
        .unwrap()
        .unwrap()
        .commit(TargetRequestId(2), 0);
    let advance = fcfs.advance(Tick(1_000_000)).unwrap();
    assert_eq!(
        advance.commands.first().map(|command| command.command),
        Some(Command::Precharge { bank: Bank(0) })
    );

    let mut frfcfs = Controller::<u8>::new(config(), settings(), Tick(0)).unwrap();
    frfcfs
        .admit_read(Tick(0), PhysicalAddress(0), 8)
        .unwrap()
        .unwrap()
        .commit(TargetRequestId(0), 0);
    frfcfs.advance(Tick(70_000)).unwrap();
    frfcfs
        .admit_read(Tick(1_000_000), PhysicalAddress(0x20000), 8)
        .unwrap()
        .unwrap()
        .commit(TargetRequestId(1), 0);
    frfcfs
        .admit_read(Tick(1_000_000), PhysicalAddress(0), 8)
        .unwrap()
        .unwrap()
        .commit(TargetRequestId(2), 0);
    let advance = frfcfs.advance(Tick(1_000_000)).unwrap();
    assert_eq!(
        advance.commands.first().map(|command| command.command),
        Some(Command::Read {
            bank: Bank(0),
            row: Row(0),
        })
    );
}

#[test]
fn close_page_policy_controller_adds_auto_precharge_to_the_burst_plan() {
    let mut controller = Controller::<u8>::new(
        config().with_page_policy(PagePolicy::Close, 0),
        settings(),
        Tick(0),
    )
    .unwrap();
    controller
        .admit_read(Tick(0), PhysicalAddress(0), 8)
        .unwrap()
        .unwrap()
        .commit(TargetRequestId(0), 0);
    let advance = controller.advance(Tick(0)).unwrap();
    assert_eq!(
        advance.commands.last().map(|command| command.command),
        Some(Command::Precharge { bank: Bank(0) })
    );
}

#[test]
fn active_powerdown_wakes_with_txp_and_records_state_time() {
    let mut controller =
        Controller::new(config().with_powerdown(true), settings(), Tick(0)).unwrap();
    controller
        .device
        .commit(
            Command::Activate {
                bank: Bank(0),
                row: Row(0),
            },
            Tick(0),
        )
        .unwrap();
    controller.advance(Tick(0)).unwrap();
    assert_eq!(controller.power_states, vec![PowerState::ActivePowerdown]);
    controller
        .admit_read(Tick(1000), PhysicalAddress(0), 8)
        .unwrap()
        .unwrap()
        .commit(TargetRequestId(0), 0);
    let advance = controller.advance(Tick(1000)).unwrap();
    assert_eq!(controller.power_states, vec![PowerState::Awake]);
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
fn qos_priorities_select_the_highest_priority_read_first() {
    let mut controller = Controller::new(
        config().with_qos_priorities(2).unwrap(),
        settings(),
        Tick(0),
    )
    .unwrap();
    controller
        .admit_read_with_priority(Tick(0), PhysicalAddress(0), 8, 0)
        .unwrap()
        .unwrap()
        .commit(TargetRequestId(0), 0);
    controller
        .admit_read_with_priority(Tick(0), PhysicalAddress(128 * 64), 8, 1)
        .unwrap()
        .unwrap()
        .commit(TargetRequestId(1), 0);
    let advance = controller.advance(Tick(0)).unwrap();
    assert_eq!(
        advance.commands.first().map(|command| command.command),
        Some(Command::Activate {
            bank: Bank(1),
            row: Row(0),
        })
    );
}

#[test]
fn fixed_priority_qos_policy_maps_requestors_to_priorities() {
    let config = config()
        .with_qos_priorities(2)
        .unwrap()
        .with_qos_policy(QosPolicyConfig::FixedPriority {
            default_priority: 0,
            requestor_priorities: vec![(2, 1)],
        })
        .unwrap();
    let mut controller = Controller::<u8>::new(config, settings(), Tick(0)).unwrap();
    controller
        .admit_read_with_requestor(Tick(0), PhysicalAddress(0), 8, 0, 1)
        .unwrap()
        .unwrap()
        .commit(TargetRequestId(0), 0);
    controller
        .admit_read_with_requestor(Tick(0), PhysicalAddress(128 * 64), 8, 0, 2)
        .unwrap()
        .unwrap()
        .commit(TargetRequestId(1), 0);
    let advance = controller.advance(Tick(0)).unwrap();
    assert_eq!(
        advance.commands.first().map(|command| command.command),
        Some(Command::Activate {
            bank: Bank(1),
            row: Row(0),
        })
    );
}

#[test]
fn precharge_powerdown_wakes_with_txp_before_activation() {
    let mut controller =
        Controller::new(config().with_powerdown(true), settings(), Tick(0)).unwrap();
    controller.advance(Tick(0)).unwrap();
    assert_eq!(
        controller.power_states,
        vec![PowerState::PrechargePowerdown]
    );
    controller
        .admit_read(Tick(1000), PhysicalAddress(0), 8)
        .unwrap()
        .unwrap()
        .commit(TargetRequestId(0), 0);
    let advance = controller.advance(Tick(1000)).unwrap();
    assert_eq!(controller.power_states, vec![PowerState::Awake]);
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
    assert_eq!(controller.power_states, vec![PowerState::SelfRefresh]);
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
    assert_eq!(controller.power_states, vec![PowerState::Awake]);
    assert_eq!(
        controller.statistics().self_refresh_ticks,
        8_000_000 - refresh_due.0
    );
    assert_eq!(
        advance.commands,
        vec![PreparedCommand {
            command: Command::Refresh,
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
        .device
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

#[test]
fn ddr5_preset_controller_uses_32_banks_and_close_adaptive_policy() {
    let config = Config::from_preset(
        Preset::DDR5_4400_4x8,
        PhysicalAddress(0)..PhysicalAddress(1 << 20),
        1_000_000_000_000,
    )
    .unwrap();
    let mut controller = Controller::<u8>::new(config, settings(), Tick(0)).unwrap();
    controller
        .admit_read(Tick(0), PhysicalAddress(0), 8)
        .unwrap()
        .unwrap()
        .commit(TargetRequestId(0), 0);
    let advance = controller.advance(Tick(0)).unwrap();
    assert_eq!(
        advance.commands.first().map(|command| command.command),
        Some(Command::Activate {
            bank: Bank(0),
            row: Row(0),
        })
    );
    assert!(
        advance
            .commands
            .iter()
            .any(|command| matches!(command.command, Command::Read { .. }))
    );
    assert_eq!(
        advance.commands.last().map(|command| command.command),
        Some(Command::Precharge { bank: Bank(0) })
    );
}

#[test]
fn hbm_presets_use_zero_bank_groups_and_two_cycle_activate() {
    for (preset, close_page) in [
        (Preset::HBM_1000_4H_1x128, false),
        (Preset::HBM_2000_4H_1x64, true),
    ] {
        let config = Config::from_preset(
            preset,
            PhysicalAddress(0)..PhysicalAddress(1 << 20),
            1_000_000_000_000,
        )
        .unwrap();
        let mut controller = Controller::<u8>::new(config, settings(), Tick(0)).unwrap();
        controller
            .admit_read(Tick(0), PhysicalAddress(0), 8)
            .unwrap()
            .unwrap()
            .commit(TargetRequestId(0), 0);
        let advance = controller.advance(Tick(0)).unwrap();
        assert_eq!(
            advance.commands.first().map(|command| command.command),
            Some(Command::Activate {
                bank: Bank(0),
                row: Row(0),
            })
        );
        assert!(
            advance
                .commands
                .iter()
                .any(|command| matches!(command.command, Command::Read { .. }))
        );
        if close_page {
            assert_eq!(
                advance.commands.last().map(|command| command.command),
                Some(Command::Precharge { bank: Bank(0) })
            );
        } else {
            assert_eq!(
                advance.commands.last().map(|command| command.command),
                Some(Command::Read {
                    bank: Bank(0),
                    row: Row(0),
                })
            );
        }
    }
}

#[test]
fn multi_rank_controller_schedules_requests_to_the_decoded_rank() {
    let config = config().with_ranks(2).unwrap();
    let mut controller = Controller::new(config, settings(), Tick(0)).unwrap();
    assert_eq!(controller.refreshes.len(), 2);
    controller
        .admit_read(Tick(0), PhysicalAddress(16 * 128 * 64), 8)
        .unwrap()
        .unwrap()
        .commit(TargetRequestId(0), 0);
    let advance = controller.advance(Tick(0)).unwrap();
    assert_eq!(
        advance.commands.first().map(|command| command.command),
        Some(Command::Activate {
            bank: Bank(16),
            row: Row(0),
        })
    );
    assert!(
        advance
            .commands
            .iter()
            .any(|command| matches!(command.command, Command::Read { bank: Bank(16), .. }))
    );
}

#[test]
fn multi_channel_controller_decodes_channel_requests_and_refreshes() {
    let config = config().with_channels(2).unwrap();
    let mut controller = Controller::new(config, settings(), Tick(0)).unwrap();
    assert_eq!(controller.refreshes.len(), 2);
    controller
        .admit_read(Tick(0), PhysicalAddress(16 * 128 * 64), 8)
        .unwrap()
        .unwrap()
        .commit(TargetRequestId(0), 0);
    let advance = controller.advance(Tick(0)).unwrap();
    assert_eq!(
        advance.commands.first().map(|command| command.command),
        Some(Command::Activate {
            bank: Bank(16),
            row: Row(0),
        })
    );
    assert!(
        advance
            .commands
            .iter()
            .any(|command| matches!(command.command, Command::Read { bank: Bank(16), .. }))
    );
}

#[test]
fn write_admission_acks_early_and_explicit_drain_runs_physical_write_once() {
    let mut controller = Controller::new(config(), settings(), Tick(0)).unwrap();
    let payload = ResponseResult::WriteAck;
    controller
        .admit_write(Tick(0), PhysicalAddress(0), 8)
        .unwrap()
        .expect("write should be admitted")
        .commit(TargetRequestId(0), payload.clone());

    let advance = controller.advance(Tick(0)).unwrap();
    assert!(advance.commands.is_empty());
    assert!(advance.due.is_empty());
    assert!(controller.pending() > 0);
    assert_eq!(controller.next_wake(), Some(Tick(10_000)));

    let advance = controller.advance(Tick(10_000)).unwrap();
    assert!(advance.commands.is_empty());
    assert_eq!(advance.due, vec![(TargetRequestId(0), payload.clone())]);
    assert!(controller.pending() > 0);
    assert_eq!(controller.next_wake(), Some(Tick(7_785_840)));

    controller.begin_drain(Tick(10_000)).unwrap();
    controller.begin_drain(Tick(10_000)).unwrap();
    assert_eq!(controller.next_wake(), Some(Tick(10_000)));

    let advance = controller.advance(Tick(10_000)).unwrap();
    assert!(advance.due.is_empty(), "host ACK must not be redelivered");
    assert_eq!(
        advance.commands,
        vec![
            PreparedCommand {
                command: Command::Activate {
                    bank: Bank(0),
                    row: Row(0),
                },
                issue_at: Tick(10_000),
            },
            PreparedCommand {
                command: Command::Write {
                    bank: Bank(0),
                    row: Row(0),
                },
                issue_at: Tick(28_320),
            },
        ]
    );
    assert!(controller.pending() > 0);
    assert_eq!(controller.next_wake(), Some(Tick(45_812)));

    let advance = controller.advance(Tick(45_812)).unwrap();
    assert!(advance.commands.is_empty());
    assert!(advance.due.is_empty());
    assert_eq!(controller.pending(), 0);
    assert_eq!(controller.next_wake(), Some(Tick(7_785_840)));

    let advance = controller.advance(Tick(7_785_840)).unwrap();
    assert_eq!(
        advance.commands,
        vec![
            PreparedCommand {
                command: Command::PrechargeAll,
                issue_at: Tick(7_785_840),
            },
            PreparedCommand {
                command: Command::Refresh,
                issue_at: Tick(7_800_000),
            },
        ]
    );
}

#[test]
fn normal_write_startup_waits_for_queue_above_positive_low_threshold() {
    let mut controller = Controller::<u8>::new(config(), settings(), Tick(0)).unwrap();
    for id in 0..2u64 {
        controller
            .admit_write(Tick(0), PhysicalAddress(id * 8_192), 8)
            .unwrap()
            .expect("write within buffer should be admitted")
            .commit(TargetRequestId(id), 0u8);
    }
    let advance = controller.advance(Tick(0)).unwrap();
    assert!(advance.commands.is_empty());
    assert!(controller.pending() > 0);
    assert_eq!(controller.next_wake(), Some(Tick(10_000)));

    let mut controller = Controller::<u8>::new(config(), settings(), Tick(0)).unwrap();
    for id in 0..3u64 {
        controller
            .admit_write(Tick(0), PhysicalAddress(id * 8_192), 8)
            .unwrap()
            .expect("write within buffer should be admitted")
            .commit(TargetRequestId(id), 0u8);
    }
    let advance = controller.advance(Tick(0)).unwrap();
    assert_eq!(
        advance.commands,
        vec![
            PreparedCommand {
                command: Command::Activate {
                    bank: Bank(0),
                    row: Row(0),
                },
                issue_at: Tick(0),
            },
            PreparedCommand {
                command: Command::Write {
                    bank: Bank(0),
                    row: Row(0),
                },
                issue_at: Tick(28_320),
            },
        ]
    );
}

#[test]
fn write_admission_overflow_leaves_queue_and_response_unchanged() {
    let mut controller = Controller::<u8>::new(
        config(),
        ControllerSettings {
            read_buffer: NonZeroUsize::new(1).unwrap(),
            write_buffer: NonZeroUsize::new(2).unwrap(),
            write_low_threshold: NonZeroUsize::new(1).unwrap(),
            write_high_threshold: NonZeroUsize::new(1).unwrap(),
            min_reads_per_switch: 1,
            min_writes_per_switch: 1,
            max_parent_requests: NonZeroUsize::new(1).unwrap(),
            scheduler: Default::default(),
            frontend_latency: Tick(10_000),
            backend_latency: Tick(10_000),
        },
        Tick(0),
    )
    .unwrap();
    let wake = controller.next_wake();
    assert_eq!(controller.pending(), 0);
    assert!(matches!(
        controller.admit_write(Tick(0), PhysicalAddress(0), 200),
        Err(AdmissionError::RequestExceedsBuffer {
            at_least_bursts: 3,
            capacity: 2
        })
    ));

    let advance = controller.advance(Tick(0)).unwrap();
    assert!(advance.commands.is_empty());
    assert!(advance.due.is_empty());
    assert!(!advance.retry);
    assert_eq!(controller.pending(), 0);
    assert_eq!(controller.next_wake(), wake);
}

#[test]
fn periodic_refresh_follows_reference_lifecycle_without_requests() {
    let mut controller = Controller::<u8>::new(config(), settings(), Tick(0)).unwrap();

    assert_eq!(controller.pending(), 0);
    assert_eq!(controller.next_wake(), Some(Tick(7_785_840)));

    let advance = controller.advance(Tick(7_785_840)).unwrap();
    assert_eq!(
        advance.commands,
        vec![PreparedCommand {
            command: Command::Refresh,
            issue_at: Tick(7_785_840),
        }]
    );
    assert!(controller.pending() > 0);
    assert_eq!(controller.next_wake(), Some(Tick(8_135_840)));

    let advance = controller.advance(Tick(8_135_840)).unwrap();
    assert!(advance.commands.is_empty());
    assert_eq!(controller.pending(), 0);
    assert_eq!(controller.next_wake(), Some(Tick(15_571_680)));

    let advance = controller.advance(Tick(15_571_680)).unwrap();
    assert_eq!(
        advance.commands,
        vec![PreparedCommand {
            command: Command::Refresh,
            issue_at: Tick(15_571_680),
        }]
    );
    assert!(controller.pending() > 0);
    assert_eq!(controller.next_wake(), Some(Tick(15_921_680)));

    let advance = controller.advance(Tick(15_921_680)).unwrap();
    assert!(advance.commands.is_empty());
    assert_eq!(controller.pending(), 0);
    assert_eq!(controller.next_wake(), Some(Tick(23_357_520)));
}

#[test]
fn refresh_recurrence_overflow_leaves_open_device_unchanged() {
    let start = Tick(u64::MAX - 9_000_000);
    let mut controller = Controller::new(config(), settings(), start).unwrap();
    let payload = ResponseResult::ReadData([0x5a; 8].into());
    controller
        .admit_read(start, PhysicalAddress(0), 8)
        .unwrap()
        .expect("read should be admitted")
        .commit(TargetRequestId(0), payload);

    let advance = controller.advance(start).unwrap();
    assert_eq!(advance.commands.len(), 2);
    while controller.pending() > 0 {
        let now = controller.next_wake().expect("pending work must wake");
        controller.advance(now).unwrap();
    }

    let due = Tick(start.0 + 7_785_840);
    assert_eq!(controller.next_wake(), Some(due));

    let burst = Burst {
        bank: Bank(0),
        row: Row(0),
        direction: Direction::Read,
    };
    let before_hit = controller
        .device
        .row_hit_at(burst)
        .expect("open bank row should be a legal candidate");
    assert!(before_hit.is_some());
    let before_preparation = controller.device.bank_preparation(burst, due, due).unwrap();
    let before_refresh = controller.device.earliest(Command::Refresh, due);
    assert_eq!(
        before_refresh,
        Err(TimingError::BankOpen {
            bank: Bank(0),
            row: Row(0),
        })
    );

    let error = controller
        .advance(due)
        .err()
        .expect("refresh recurrence overflow must fail the advance");
    assert!(error.contains("refresh"), "unexpected error: {error}");

    assert_eq!(
        controller.device.bank_preparation(burst, due, due).unwrap(),
        before_preparation
    );
    let after_hit = controller
        .device
        .row_hit_at(burst)
        .expect("open bank row should still be a legal candidate");
    assert_eq!(
        after_hit, before_hit,
        "failed refresh must not disturb open row device state"
    );
    assert_eq!(
        controller.device.earliest(Command::Refresh, due),
        before_refresh,
        "failed refresh must not disturb refresh command legality"
    );
}

#[test]
fn cold_read_delivers_once_after_device_ready_and_host_latency() {
    let mut controller = Controller::new(config(), settings(), Tick(0)).unwrap();

    let admission = controller
        .admit_read(Tick(0), PhysicalAddress(0), 8)
        .unwrap()
        .expect("cold read should be admitted");
    let payload = ResponseResult::ReadData([0xab; 8].into());
    admission.commit(TargetRequestId(0), payload.clone());

    assert_eq!(controller.next_wake(), Some(Tick(0)));
    assert_eq!(controller.pending(), 1);

    let advance = controller.advance(Tick(0)).unwrap();
    assert!(advance.due.is_empty());
    assert!(!advance.retry);
    assert_eq!(
        advance.commands,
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
    assert_eq!(controller.next_wake(), Some(Tick(3_332)));
    assert_eq!(controller.pending(), 1);

    let advance = controller.advance(Tick(3_332)).unwrap();
    assert!(advance.due.is_empty());
    assert!(advance.commands.is_empty());
    assert!(!advance.retry);
    assert_eq!(controller.next_wake(), Some(Tick(45_812)));
    assert_eq!(controller.pending(), 1);

    let advance = controller.advance(Tick(45_812)).unwrap();
    assert!(advance.due.is_empty());
    assert!(advance.commands.is_empty());
    assert!(!advance.retry);
    assert_eq!(controller.next_wake(), Some(Tick(65_812)));
    assert_eq!(controller.pending(), 1);

    let advance = controller.advance(Tick(65_812)).unwrap();
    assert!(advance.commands.is_empty());
    assert!(!advance.retry);
    assert_eq!(advance.due, vec![(TargetRequestId(0), payload)]);
    assert_eq!(controller.next_wake(), Some(Tick(7_785_840)));
    assert_eq!(controller.pending(), 0);
}

#[test]
fn read_buffer_one_refills_after_first_burst_retires() {
    let mut controller = Controller::<u8>::new(
        config(),
        ControllerSettings {
            read_buffer: NonZeroUsize::new(1).unwrap(),
            write_buffer: NonZeroUsize::new(4).unwrap(),
            write_low_threshold: NonZeroUsize::new(2).unwrap(),
            write_high_threshold: NonZeroUsize::new(3).unwrap(),
            min_reads_per_switch: 1,
            min_writes_per_switch: 2,
            max_parent_requests: NonZeroUsize::new(2).unwrap(),
            scheduler: Default::default(),
            frontend_latency: Tick(10_000),
            backend_latency: Tick(10_000),
        },
        Tick(0),
    )
    .unwrap();

    let mut advanced_through = Tick(0);
    let mut at = |tick: Tick| {
        assert!(
            tick.0 >= advanced_through.0,
            "controller time must advance monotonically"
        );
        advanced_through = tick;
        tick
    };

    let admission = controller
        .admit_read(at(Tick(0)), PhysicalAddress(0), 8)
        .unwrap()
        .expect("first read should be admitted");
    admission.commit(TargetRequestId(0), 0u8);

    let advance = controller.advance(at(Tick(0))).unwrap();
    assert!(advance.due.is_empty());
    assert!(!advance.retry);
    assert_eq!(
        advance.commands,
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

    let rejected = controller
        .admit_read(at(Tick(1)), PhysicalAddress(0), 8)
        .unwrap();
    assert!(rejected.is_none());
    assert_eq!(controller.pending(), 1);
    assert_eq!(controller.next_wake(), Some(Tick(3_332)));

    let advance = controller.advance(at(Tick(3_332))).unwrap();
    assert!(advance.due.is_empty());
    assert!(advance.commands.is_empty());
    assert!(!advance.retry);
    assert_eq!(controller.next_wake(), Some(Tick(45_812)));
    assert_eq!(controller.pending(), 1);

    let advance = controller.advance(at(Tick(45_811))).unwrap();
    assert!(advance.due.is_empty());
    assert!(advance.commands.is_empty());
    assert!(!advance.retry);
    assert_eq!(controller.next_wake(), Some(Tick(45_812)));
    assert_eq!(controller.pending(), 1);

    let rejected = controller
        .admit_read(at(Tick(45_811)), PhysicalAddress(0), 8)
        .unwrap();
    assert!(rejected.is_none());
    assert_eq!(controller.pending(), 1);
    assert_eq!(controller.next_wake(), Some(Tick(45_812)));

    let advance = controller.advance(at(Tick(45_812))).unwrap();
    assert!(advance.due.is_empty());
    assert!(advance.commands.is_empty());
    assert!(advance.retry);
    assert_eq!(controller.next_wake(), Some(Tick(65_812)));
    assert_eq!(controller.pending(), 1);

    let admission = controller
        .admit_read(at(Tick(45_812)), PhysicalAddress(0), 8)
        .unwrap()
        .expect("second read should be admitted after first burst retires");
    admission.commit(TargetRequestId(1), 1u8);
    assert_eq!(controller.pending(), 2);

    let advance = controller.advance(at(Tick(45_812))).unwrap();
    assert!(advance.due.is_empty());
    assert!(!advance.retry);
    assert_eq!(
        advance.commands,
        vec![PreparedCommand {
            command: Command::Read {
                bank: Bank(0),
                row: Row(0),
            },
            issue_at: Tick(45_812),
        }]
    );
    assert_eq!(controller.next_wake(), Some(Tick(63_304)));
    assert_eq!(controller.pending(), 2);

    let advance = controller.advance(at(Tick(63_304))).unwrap();
    assert!(advance.due.is_empty());
    assert!(advance.commands.is_empty());
    assert!(!advance.retry);
    assert_eq!(controller.next_wake(), Some(Tick(65_812)));
    assert_eq!(controller.pending(), 2);

    let advance = controller.advance(at(Tick(65_812))).unwrap();
    assert!(advance.commands.is_empty());
    assert!(!advance.retry);
    assert_eq!(advance.due, vec![(TargetRequestId(0), 0u8)]);
    assert_eq!(controller.next_wake(), Some(Tick(83_304)));
    assert_eq!(controller.pending(), 1);

    let advance = controller.advance(at(Tick(83_304))).unwrap();
    assert!(advance.commands.is_empty());
    assert!(!advance.retry);
    assert_eq!(advance.due, vec![(TargetRequestId(1), 1u8)]);
    assert_eq!(controller.next_wake(), Some(Tick(7_785_840)));
    assert_eq!(controller.pending(), 0);
}

#[test]
fn retry_waits_for_free_parent_slot_after_read_burst_retires() {
    let mut controller = Controller::<u8>::new(
        config(),
        ControllerSettings {
            read_buffer: NonZeroUsize::new(1).unwrap(),
            write_buffer: NonZeroUsize::new(4).unwrap(),
            write_low_threshold: NonZeroUsize::new(2).unwrap(),
            write_high_threshold: NonZeroUsize::new(3).unwrap(),
            min_reads_per_switch: 1,
            min_writes_per_switch: 2,
            max_parent_requests: NonZeroUsize::new(1).unwrap(),
            scheduler: Default::default(),
            frontend_latency: Tick(10_000),
            backend_latency: Tick(10_000),
        },
        Tick(0),
    )
    .unwrap();

    let mut advanced_through = Tick(0);
    let mut at = |tick: Tick| {
        assert!(
            tick.0 >= advanced_through.0,
            "controller time must advance monotonically"
        );
        advanced_through = tick;
        tick
    };

    let admission = controller
        .admit_read(at(Tick(0)), PhysicalAddress(0), 8)
        .unwrap()
        .expect("first read should be admitted");
    admission.commit(TargetRequestId(0), 0u8);

    let advance = controller.advance(at(Tick(0))).unwrap();
    assert!(advance.due.is_empty());
    assert!(!advance.retry);
    assert_eq!(controller.next_wake(), Some(Tick(3_332)));

    let rejected = controller
        .admit_read(at(Tick(1)), PhysicalAddress(0), 8)
        .unwrap();
    assert!(rejected.is_none());
    assert_eq!(controller.pending(), 1);

    let advance = controller.advance(at(Tick(3_332))).unwrap();
    assert!(advance.due.is_empty());
    assert!(advance.commands.is_empty());
    assert!(!advance.retry);
    assert_eq!(controller.next_wake(), Some(Tick(45_812)));
    assert_eq!(controller.pending(), 1);

    let advance = controller.advance(at(Tick(45_812))).unwrap();
    assert!(advance.due.is_empty());
    assert!(advance.commands.is_empty());
    assert!(
        !advance.retry,
        "read burst freed but parent slot still held"
    );
    assert_eq!(controller.next_wake(), Some(Tick(65_812)));
    assert_eq!(controller.pending(), 1);

    let rejected = controller
        .admit_read(at(Tick(45_812)), PhysicalAddress(0), 8)
        .unwrap();
    assert!(rejected.is_none());
    assert_eq!(controller.pending(), 1);
    assert_eq!(controller.next_wake(), Some(Tick(65_812)));

    let advance = controller.advance(at(Tick(65_812))).unwrap();
    assert!(advance.commands.is_empty());
    assert!(
        advance.retry,
        "retry must fire once both read burst and parent slots are free"
    );
    assert_eq!(advance.due, vec![(TargetRequestId(0), 0u8)]);
    assert_eq!(controller.pending(), 0);

    let admission = controller
        .admit_read(at(Tick(65_812)), PhysicalAddress(0), 8)
        .unwrap()
        .expect("second read should be admitted once parent slot frees");
    admission.commit(TargetRequestId(1), 1u8);
    assert_eq!(controller.pending(), 1);

    let mut delivered_id1 = 0;
    let mut iterations = 0;
    while controller.pending() > 0 {
        let wake = controller
            .next_wake()
            .expect("pending work must have a wake");
        iterations += 1;
        assert!(
            iterations <= 8,
            "unexpected repeated wakes while delivering second read"
        );
        let advance = controller.advance(at(wake)).unwrap();
        for (id, _) in &advance.due {
            if *id == TargetRequestId(1) {
                delivered_id1 += 1;
            }
        }
    }

    assert_eq!(delivered_id1, 1);
    assert_eq!(controller.pending(), 0);
}

#[test]
fn cross_burst_read_aggregates_into_single_parent_delivery() {
    let mut narrow = Controller::<u8>::new(
        config(),
        ControllerSettings {
            read_buffer: NonZeroUsize::new(1).unwrap(),
            write_buffer: NonZeroUsize::new(4).unwrap(),
            write_low_threshold: NonZeroUsize::new(2).unwrap(),
            write_high_threshold: NonZeroUsize::new(3).unwrap(),
            min_reads_per_switch: 1,
            min_writes_per_switch: 2,
            max_parent_requests: NonZeroUsize::new(2).unwrap(),
            scheduler: Default::default(),
            frontend_latency: Tick(10_000),
            backend_latency: Tick(10_000),
        },
        Tick(0),
    )
    .unwrap();
    let narrow_wake = narrow.next_wake();
    assert_eq!(narrow.pending(), 0);
    assert!(matches!(
        narrow.admit_read(Tick(0), PhysicalAddress(60), 8),
        Err(AdmissionError::RequestExceedsBuffer {
            at_least_bursts: 2,
            capacity: 1
        })
    ));
    assert_eq!(narrow.pending(), 0);
    assert_eq!(narrow.next_wake(), narrow_wake);

    let payload = ResponseResult::ReadData([0xa0, 0xa1, 0xa2, 0xa3, 0xa4, 0xa5, 0xa6, 0xa7].into());
    let mut controller = Controller::new(
        config(),
        ControllerSettings {
            read_buffer: NonZeroUsize::new(2).unwrap(),
            write_buffer: NonZeroUsize::new(4).unwrap(),
            write_low_threshold: NonZeroUsize::new(2).unwrap(),
            write_high_threshold: NonZeroUsize::new(3).unwrap(),
            min_reads_per_switch: 1,
            min_writes_per_switch: 2,
            max_parent_requests: NonZeroUsize::new(2).unwrap(),
            scheduler: Default::default(),
            frontend_latency: Tick(10_000),
            backend_latency: Tick(10_000),
        },
        Tick(0),
    )
    .unwrap();
    let admission = controller
        .admit_read(Tick(0), PhysicalAddress(60), 8)
        .unwrap()
        .expect("cross-burst read should be admitted");
    admission.commit(TargetRequestId(7), payload.clone());
    assert_eq!(controller.pending(), 1);
    assert_eq!(controller.next_wake(), Some(Tick(0)));

    let advance = controller.advance(Tick(0)).unwrap();
    assert!(advance.due.is_empty());
    assert!(!advance.retry);
    assert_eq!(
        advance.commands,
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
    assert_eq!(controller.next_wake(), Some(Tick(3_332)));
    assert_eq!(controller.pending(), 1);

    let advance = controller.advance(Tick(3_332)).unwrap();
    assert!(advance.due.is_empty());
    assert!(!advance.retry);
    assert_eq!(
        advance.commands,
        vec![PreparedCommand {
            command: Command::Read {
                bank: Bank(0),
                row: Row(0),
            },
            issue_at: Tick(33_320),
        }]
    );
    assert_eq!(controller.next_wake(), Some(Tick(8_332)));
    assert_eq!(controller.pending(), 1);

    let advance = controller.advance(Tick(8_332)).unwrap();
    assert!(advance.due.is_empty());
    assert!(advance.commands.is_empty());
    assert!(!advance.retry);
    assert_eq!(controller.next_wake(), Some(Tick(45_812)));
    assert_eq!(controller.pending(), 1);

    let advance = controller.advance(Tick(45_812)).unwrap();
    assert!(advance.due.is_empty());
    assert!(advance.commands.is_empty());
    assert!(!advance.retry);
    assert_eq!(controller.next_wake(), Some(Tick(50_812)));
    assert_eq!(controller.pending(), 1);

    let advance = controller.advance(Tick(50_812)).unwrap();
    assert!(advance.due.is_empty());
    assert!(advance.commands.is_empty());
    assert!(!advance.retry);
    assert_eq!(controller.next_wake(), Some(Tick(70_812)));
    assert_eq!(controller.pending(), 1);

    let advance = controller.advance(Tick(70_812)).unwrap();
    assert!(advance.commands.is_empty());
    assert!(!advance.retry);
    assert_eq!(advance.due, vec![(TargetRequestId(7), payload)]);
    assert_eq!(controller.next_wake(), Some(Tick(7_785_840)));
    assert_eq!(controller.pending(), 0);
}

#[test]
fn frfcfs_prefers_seamless_bank_then_prioritized_row_miss() {
    let mut controller = Controller::new(config(), settings(), Tick(0)).unwrap();
    let payload_a = ResponseResult::ReadData([0xa0; 8].into());
    let payload_b = ResponseResult::ReadData([0xb0; 8].into());
    let payload_c = ResponseResult::ReadData([0xc0; 8].into());

    controller
        .admit_read(Tick(0), PhysicalAddress(0), 8)
        .unwrap()
        .expect("read A should be admitted")
        .commit(TargetRequestId(0), payload_a.clone());
    let advance = controller.advance(Tick(0)).unwrap();
    assert_eq!(
        advance.commands,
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

    controller
        .admit_read(Tick(1_000), PhysicalAddress(131_072), 8)
        .unwrap()
        .expect("read B should be admitted")
        .commit(TargetRequestId(1), payload_b.clone());
    controller
        .admit_read(Tick(2_000), PhysicalAddress(8_192), 8)
        .unwrap()
        .expect("read C should be admitted")
        .commit(TargetRequestId(2), payload_c.clone());
    assert_eq!(controller.next_wake(), Some(Tick(3_332)));

    let advance = controller.advance(Tick(3_332)).unwrap();
    assert_eq!(
        advance.commands,
        vec![
            PreparedCommand {
                command: Command::Activate {
                    bank: Bank(1),
                    row: Row(0),
                },
                issue_at: Tick(3_332),
            },
            PreparedCommand {
                command: Command::Read {
                    bank: Bank(1),
                    row: Row(0),
                },
                issue_at: Tick(31_652),
            },
        ]
    );
    assert_eq!(controller.pending(), 3);
    assert_eq!(controller.next_wake(), Some(Tick(6_664)));

    let advance = controller.advance(Tick(6_664)).unwrap();
    assert_eq!(
        advance.commands,
        vec![
            PreparedCommand {
                command: Command::Precharge { bank: Bank(0) },
                issue_at: Tick(35_820),
            },
            PreparedCommand {
                command: Command::Activate {
                    bank: Bank(0),
                    row: Row(1),
                },
                issue_at: Tick(49_980),
            },
            PreparedCommand {
                command: Command::Read {
                    bank: Bank(0),
                    row: Row(1),
                },
                issue_at: Tick(64_140),
            },
        ]
    );
    assert_eq!(controller.pending(), 3);

    let mut completions = Vec::new();
    let mut iterations = 0;
    let mut last = Tick(6_664);
    while controller.pending() > 0 {
        let wake = controller
            .next_wake()
            .expect("pending work must have a wake");
        iterations += 1;
        assert!(iterations <= 12, "controller spun on repeated wakes");
        assert!(
            wake.0 > last.0,
            "completed work must advance time past {}",
            last.0
        );
        last = wake;
        let advance = controller.advance(wake).unwrap();
        assert!(!advance.retry);
        completions.extend(advance.due);
    }

    assert_eq!(
        completions,
        vec![
            (TargetRequestId(0), payload_a),
            (TargetRequestId(2), payload_c),
            (TargetRequestId(1), payload_b),
        ]
    );
    assert_eq!(controller.pending(), 0);
}

#[test]
fn read_refresh_interleaving_emits_exact_commands_and_single_responses() {
    let mut controller = Controller::new(config(), settings(), Tick(0)).unwrap();

    let first_payload = ResponseResult::ReadData([0x11; 8].into());
    controller
        .admit_read(Tick(0), PhysicalAddress(0), 8)
        .unwrap()
        .expect("first read should be admitted")
        .commit(TargetRequestId(0), first_payload.clone());

    let advance = controller.advance(Tick(0)).unwrap();
    assert_eq!(
        advance.commands,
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
    assert_eq!(controller.next_wake(), Some(Tick(3_332)));
    assert_eq!(controller.pending(), 1);

    let advance = controller.advance(Tick(3_332)).unwrap();
    assert!(advance.commands.is_empty());
    assert!(advance.due.is_empty());
    assert_eq!(controller.next_wake(), Some(Tick(45_812)));
    assert_eq!(controller.pending(), 1);

    let advance = controller.advance(Tick(45_812)).unwrap();
    assert!(advance.commands.is_empty());
    assert!(advance.due.is_empty());
    assert_eq!(controller.next_wake(), Some(Tick(65_812)));
    assert_eq!(controller.pending(), 1);

    let advance = controller.advance(Tick(65_812)).unwrap();
    assert!(advance.commands.is_empty());
    assert_eq!(advance.due, vec![(TargetRequestId(0), first_payload)]);
    assert_eq!(controller.pending(), 0);
    assert_eq!(controller.next_wake(), Some(Tick(7_785_840)));

    let advance = controller.advance(Tick(7_785_840)).unwrap();
    assert_eq!(
        advance.commands,
        vec![
            PreparedCommand {
                command: Command::PrechargeAll,
                issue_at: Tick(7_785_840),
            },
            PreparedCommand {
                command: Command::Refresh,
                issue_at: Tick(7_800_000),
            },
        ]
    );
    assert_eq!(controller.pending(), 1);
    assert_eq!(controller.next_wake(), Some(Tick(8_150_000)));

    let advance = controller.advance(Tick(8_150_000)).unwrap();
    assert!(advance.commands.is_empty());
    assert!(advance.due.is_empty());
    assert_eq!(controller.pending(), 0);
    assert_eq!(controller.next_wake(), Some(Tick(15_571_680)));

    let second_read_at = Tick(12_000_000);
    let expected_activate = Tick(12_000_000);
    let expected_read = Tick(12_014_160);
    let expected_ready = Tick(12_031_652);
    let expected_response = Tick(12_051_652);

    let second_payload = ResponseResult::ReadData([0x22; 8].into());
    controller
        .admit_read(second_read_at, PhysicalAddress(0), 8)
        .unwrap()
        .expect("second read should be admitted after the first refresh")
        .commit(TargetRequestId(1), second_payload.clone());
    assert_eq!(controller.pending(), 1);
    assert_eq!(controller.next_wake(), Some(second_read_at));

    let advance = controller.advance(second_read_at).unwrap();
    assert_eq!(
        advance.commands,
        vec![
            PreparedCommand {
                command: Command::Activate {
                    bank: Bank(0),
                    row: Row(0),
                },
                issue_at: expected_activate,
            },
            PreparedCommand {
                command: Command::Read {
                    bank: Bank(0),
                    row: Row(0),
                },
                issue_at: expected_read,
            },
        ]
    );
    assert_eq!(controller.next_wake(), Some(expected_ready));
    assert_eq!(controller.pending(), 1);

    let advance = controller.advance(expected_ready).unwrap();
    assert!(advance.commands.is_empty());
    assert!(advance.due.is_empty());
    assert_eq!(controller.next_wake(), Some(expected_response));
    assert_eq!(controller.pending(), 1);

    let advance = controller.advance(expected_response).unwrap();
    assert!(advance.commands.is_empty());
    assert_eq!(advance.due, vec![(TargetRequestId(1), second_payload)]);
    assert_eq!(controller.pending(), 0);
    assert_eq!(controller.next_wake(), Some(Tick(15_571_680)));

    let advance = controller.advance(Tick(15_571_680)).unwrap();
    assert_eq!(
        advance.commands,
        vec![
            PreparedCommand {
                command: Command::PrechargeAll,
                issue_at: Tick(15_571_680),
            },
            PreparedCommand {
                command: Command::Refresh,
                issue_at: Tick(15_585_840),
            },
        ]
    );
    assert_eq!(controller.pending(), 1);
    assert_eq!(controller.next_wake(), Some(Tick(15_935_840)));

    let advance = controller.advance(Tick(15_935_840)).unwrap();
    assert!(advance.commands.is_empty());
    assert!(advance.due.is_empty());
    assert_eq!(controller.pending(), 0);
    assert_eq!(controller.next_wake(), Some(Tick(23_357_520)));
}

#[test]
fn write_mode_continues_at_low_threshold_until_batch_completes() {
    let mut controller = Controller::new(config(), settings(), Tick(0)).unwrap();

    let payload = ResponseResult::WriteAck;
    for id in 0..3u64 {
        controller
            .admit_write(Tick(0), PhysicalAddress(id * 8_192), 8)
            .unwrap()
            .expect("write within buffer should be admitted")
            .commit(TargetRequestId(id), payload.clone());
    }
    assert_eq!(controller.pending(), 6);

    let advance = controller.advance(Tick(0)).unwrap();
    assert!(advance.due.is_empty());
    assert_eq!(
        advance.commands,
        vec![
            PreparedCommand {
                command: Command::Activate {
                    bank: Bank(0),
                    row: Row(0),
                },
                issue_at: Tick(0),
            },
            PreparedCommand {
                command: Command::Write {
                    bank: Bank(0),
                    row: Row(0),
                },
                issue_at: Tick(28_320),
            },
        ]
    );

    let advance = controller.advance(Tick(3_332)).unwrap();
    assert!(advance.due.is_empty());
    assert_eq!(
        advance.commands,
        vec![
            PreparedCommand {
                command: Command::Activate {
                    bank: Bank(1),
                    row: Row(0),
                },
                issue_at: Tick(3_332),
            },
            PreparedCommand {
                command: Command::Write {
                    bank: Bank(1),
                    row: Row(0),
                },
                issue_at: Tick(31_652),
            },
        ]
    );

    let advance = controller.advance(Tick(6_664)).unwrap();
    assert!(advance.due.is_empty());
    assert_eq!(
        advance.commands,
        vec![
            PreparedCommand {
                command: Command::Activate {
                    bank: Bank(2),
                    row: Row(0),
                },
                issue_at: Tick(6_664),
            },
            PreparedCommand {
                command: Command::Write {
                    bank: Bank(2),
                    row: Row(0),
                },
                issue_at: Tick(34_984),
            },
        ]
    );

    let advance = controller.advance(Tick(10_000)).unwrap();
    assert!(advance.commands.is_empty());
    assert_eq!(
        advance.due,
        vec![
            (TargetRequestId(0), payload.clone()),
            (TargetRequestId(1), payload.clone()),
            (TargetRequestId(2), payload.clone()),
        ]
    );

    for end in [Tick(45_812), Tick(49_144), Tick(52_476)] {
        let advance = controller.advance(end).unwrap();
        assert!(advance.commands.is_empty());
        assert!(advance.due.is_empty());
    }
    assert_eq!(controller.pending(), 0);
    assert_eq!(controller.next_wake(), Some(Tick(7_785_840)));
}

#[test]
fn mixed_turnaround_uses_one_issue_pipeline_and_defers_low_write_until_drain() {
    let mut controller = Controller::new(config(), settings(), Tick(0)).unwrap();
    let ack = ResponseResult::WriteAck;
    let read = ResponseResult::ReadData([0x4a; 8].into());

    for id in 0..3u64 {
        controller
            .admit_write(Tick(0), PhysicalAddress(id * 8_192), 8)
            .unwrap()
            .expect("write within buffer should be admitted")
            .commit(TargetRequestId(id), ack.clone());
    }
    assert_eq!(controller.pending(), 6);

    let advance = controller.advance(Tick(0)).unwrap();
    assert!(advance.due.is_empty());
    assert_eq!(
        advance.commands,
        vec![
            PreparedCommand {
                command: Command::Activate {
                    bank: Bank(0),
                    row: Row(0),
                },
                issue_at: Tick(0),
            },
            PreparedCommand {
                command: Command::Write {
                    bank: Bank(0),
                    row: Row(0),
                },
                issue_at: Tick(28_320),
            },
        ]
    );

    controller
        .admit_read(Tick(2_000), PhysicalAddress(32_768), 8)
        .unwrap()
        .expect("read within buffer should be admitted")
        .commit(TargetRequestId(3), read.clone());
    assert_eq!(controller.pending(), 7);

    let advance = controller.advance(Tick(2_000)).unwrap();
    assert!(advance.commands.is_empty());
    assert!(advance.due.is_empty());

    let advance = controller.advance(Tick(3_332)).unwrap();
    assert!(advance.due.is_empty());
    assert_eq!(
        advance.commands,
        vec![
            PreparedCommand {
                command: Command::Activate {
                    bank: Bank(1),
                    row: Row(0),
                },
                issue_at: Tick(3_332),
            },
            PreparedCommand {
                command: Command::Write {
                    bank: Bank(1),
                    row: Row(0),
                },
                issue_at: Tick(31_652),
            },
        ]
    );

    let advance = controller.advance(Tick(6_664)).unwrap();
    assert!(advance.due.is_empty());
    assert_eq!(
        advance.commands,
        vec![
            PreparedCommand {
                command: Command::Activate {
                    bank: Bank(4),
                    row: Row(0),
                },
                issue_at: Tick(6_664),
            },
            PreparedCommand {
                command: Command::Read {
                    bank: Bank(4),
                    row: Row(0),
                },
                issue_at: Tick(54_144),
            },
        ]
    );

    let advance = controller.advance(Tick(10_000)).unwrap();
    assert!(advance.commands.is_empty());
    assert_eq!(
        advance.due,
        vec![
            (TargetRequestId(0), ack.clone()),
            (TargetRequestId(1), ack.clone()),
            (TargetRequestId(2), ack.clone()),
        ]
    );

    let advance = controller.advance(Tick(71_636)).unwrap();
    assert!(advance.commands.is_empty());
    assert!(advance.due.is_empty());
    assert_eq!(controller.next_wake(), Some(Tick(91_636)));

    controller.begin_drain(Tick(91_636)).unwrap();
    let advance = controller.advance(Tick(91_636)).unwrap();
    assert_eq!(
        advance.commands,
        vec![
            PreparedCommand {
                command: Command::Activate {
                    bank: Bank(2),
                    row: Row(0),
                },
                issue_at: Tick(91_636),
            },
            PreparedCommand {
                command: Command::Write {
                    bank: Bank(2),
                    row: Row(0),
                },
                issue_at: Tick(105_796),
            },
        ]
    );
    assert_eq!(advance.due, vec![(TargetRequestId(3), read)]);

    let advance = controller.advance(Tick(123_288)).unwrap();
    assert!(advance.commands.is_empty());
    assert!(advance.due.is_empty());
    assert_eq!(controller.pending(), 0);
}

#[test]
fn queued_write_burst_merge_keeps_first_fragment_and_rejects_oversized_premerge() {
    let mut controller = Controller::<u8>::new(
        config(),
        ControllerSettings {
            write_buffer: NonZeroUsize::new(2).unwrap(),
            write_low_threshold: NonZeroUsize::new(1).unwrap(),
            write_high_threshold: NonZeroUsize::new(1).unwrap(),
            ..settings()
        },
        Tick(0),
    )
    .unwrap();

    controller
        .admit_write(Tick(0), PhysicalAddress(0), 4)
        .unwrap()
        .expect("first write should be admitted")
        .commit(TargetRequestId(0), 0u8);
    controller
        .admit_write(Tick(0), PhysicalAddress(4), 4)
        .unwrap()
        .expect("second write in the same burst should merge")
        .commit(TargetRequestId(1), 1u8);
    assert_eq!(controller.pending(), 3);

    let advance = controller.advance(Tick(0)).unwrap();
    assert!(advance.commands.is_empty());
    assert!(advance.due.is_empty());
    assert!(!advance.retry);
    assert_eq!(controller.pending(), 3);
    assert_eq!(controller.next_wake(), Some(Tick(10_000)));

    let rejected = controller
        .admit_write(Tick(10_000), PhysicalAddress(60), 8)
        .unwrap();
    assert!(rejected.is_none());
    assert_eq!(controller.pending(), 3);

    let advance = controller.advance(Tick(10_000)).unwrap();
    assert!(advance.commands.is_empty());
    assert!(
        !advance.retry,
        "unrelated write ACKs must not retry a write-buffer rejection"
    );
    assert_eq!(
        advance.due,
        vec![(TargetRequestId(0), 0u8), (TargetRequestId(1), 1u8)]
    );
    assert_eq!(controller.pending(), 1);

    assert_eq!(controller.next_wake(), Some(Tick(10_001)));
    let advance = controller.advance(Tick(10_001)).unwrap();
    assert_eq!(
        advance.commands,
        vec![
            PreparedCommand {
                command: Command::Activate {
                    bank: Bank(0),
                    row: Row(0),
                },
                issue_at: Tick(10_001),
            },
            PreparedCommand {
                command: Command::Write {
                    bank: Bank(0),
                    row: Row(0),
                },
                issue_at: Tick(28_320),
            },
        ]
    );
    assert!(advance.retry);
    assert!(advance.due.is_empty());
    assert_eq!(controller.pending(), 1);
    assert_eq!(controller.next_wake(), Some(Tick(45_812)));

    let advance = controller.advance(Tick(45_812)).unwrap();
    assert!(advance.commands.is_empty());
    assert!(advance.due.is_empty());
    assert!(!advance.retry);
    assert_eq!(controller.pending(), 0);
    assert_eq!(controller.next_wake(), Some(Tick(7_785_840)));
}

#[test]
fn partial_cross_burst_forwarding_occupies_only_nonforwarded_read_slots() {
    let mut controller = Controller::new(
        config(),
        ControllerSettings {
            read_buffer: NonZeroUsize::new(2).unwrap(),
            ..settings()
        },
        Tick(0),
    )
    .unwrap();
    let ack = ResponseResult::WriteAck;
    let payload_a =
        ResponseResult::ReadData([0xa0, 0xa1, 0xa2, 0xa3, 0xa4, 0xa5, 0xa6, 0xa7].into());
    let payload_b =
        ResponseResult::ReadData([0xb0, 0xb1, 0xb2, 0xb3, 0xb4, 0xb5, 0xb6, 0xb7].into());

    controller
        .admit_write(Tick(0), PhysicalAddress(60), 4)
        .unwrap()
        .expect("write should be admitted")
        .commit(TargetRequestId(0), ack.clone());

    controller
        .admit_read(Tick(0), PhysicalAddress(60), 8)
        .unwrap()
        .expect("partially forwardable read should be admitted")
        .commit(TargetRequestId(1), payload_a.clone());

    controller
        .admit_read(Tick(0), PhysicalAddress(8_192), 8)
        .unwrap()
        .expect("independent read should fit the remaining read slot")
        .commit(TargetRequestId(2), payload_b.clone());

    let rejected = controller
        .admit_read(Tick(0), PhysicalAddress(60), 4)
        .unwrap();
    assert!(
        rejected.is_none(),
        "full read buffer must gate admission even when forwarding would use no slot"
    );
    assert!(matches!(
        controller.state.read_retry,
        Some(RetryWait {
            parent_blocked: false
        })
    ));
    assert_eq!(controller.pending(), 4);

    let advance = controller.advance(Tick(0)).unwrap();
    assert!(advance.due.is_empty());
    assert!(!advance.retry);
    assert_eq!(
        advance.commands,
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

    let advance = controller.advance(Tick(3_332)).unwrap();
    assert!(advance.due.is_empty());
    assert!(!advance.retry);
    assert_eq!(
        advance.commands,
        vec![
            PreparedCommand {
                command: Command::Activate {
                    bank: Bank(1),
                    row: Row(0),
                },
                issue_at: Tick(3_332),
            },
            PreparedCommand {
                command: Command::Read {
                    bank: Bank(1),
                    row: Row(0),
                },
                issue_at: Tick(31_652),
            },
        ]
    );

    let advance = controller.advance(Tick(10_000)).unwrap();
    assert!(!advance.retry);
    assert_eq!(advance.due, vec![(TargetRequestId(0), ack.clone())]);

    let advance = controller.advance(Tick(45_812)).unwrap();
    assert!(advance.commands.is_empty());
    assert!(advance.due.is_empty());
    assert!(
        advance.retry,
        "released read burst must retry the buffer-only rejection"
    );

    let advance = controller.advance(Tick(49_144)).unwrap();
    assert!(advance.commands.is_empty());
    assert!(advance.due.is_empty());
    assert!(!advance.retry);

    let advance = controller.advance(Tick(65_812)).unwrap();
    assert!(!advance.retry);
    assert_eq!(advance.due, vec![(TargetRequestId(1), payload_a.clone())]);

    let advance = controller.advance(Tick(69_144)).unwrap();
    assert!(!advance.retry);
    assert_eq!(advance.due, vec![(TargetRequestId(2), payload_b.clone())]);

    controller.begin_drain(Tick(69_144)).unwrap();
    let advance = controller.advance(Tick(69_144)).unwrap();
    assert!(advance.due.is_empty());
    assert_eq!(
        advance.commands,
        vec![PreparedCommand {
            command: Command::Write {
                bank: Bank(0),
                row: Row(0),
            },
            issue_at: Tick(69_144),
        }]
    );
    assert_eq!(controller.pending(), 1);

    let advance = controller.advance(Tick(86_636)).unwrap();
    assert!(advance.commands.is_empty());
    assert!(advance.due.is_empty(), "write ACK must not be redelivered");
    assert_eq!(controller.pending(), 0);
}

#[test]
fn read_forwards_only_when_contained_in_one_queued_write_origin_range() {
    let mut controller = Controller::new(config(), settings(), Tick(0)).unwrap();
    let ack = ResponseResult::WriteAck;
    let payload_a = ResponseResult::ReadData([0xaa, 0xab, 0xac, 0xad].into());
    let payload_b =
        ResponseResult::ReadData([0xb0, 0xb1, 0xb2, 0xb3, 0xb4, 0xb5, 0xb6, 0xb7].into());

    controller
        .admit_write(Tick(0), PhysicalAddress(0), 4)
        .unwrap()
        .expect("first write should be admitted")
        .commit(TargetRequestId(0), ack.clone());
    controller
        .admit_write(Tick(0), PhysicalAddress(4), 4)
        .unwrap()
        .expect("second write should merge into the first burst entry")
        .commit(TargetRequestId(1), ack.clone());

    controller
        .admit_read(Tick(0), PhysicalAddress(0), 4)
        .unwrap()
        .expect("read fully inside the first write origin should be forwarded")
        .commit(TargetRequestId(2), payload_a.clone());
    controller
        .admit_read(Tick(0), PhysicalAddress(0), 8)
        .unwrap()
        .expect("read spanning the merged write origins may still be queued")
        .commit(TargetRequestId(3), payload_b.clone());
    assert_eq!(controller.pending(), 5);

    let advance = controller.advance(Tick(0)).unwrap();
    assert!(advance.due.is_empty());
    assert!(!advance.retry);
    assert_eq!(
        advance.commands,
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
    assert_eq!(controller.pending(), 5);

    let advance = controller.advance(Tick(10_000)).unwrap();
    assert!(advance.commands.is_empty());
    assert!(!advance.retry);
    assert_eq!(
        advance.due,
        vec![
            (TargetRequestId(0), ack.clone()),
            (TargetRequestId(1), ack.clone()),
            (TargetRequestId(2), payload_a.clone()),
        ]
    );
    assert_eq!(controller.pending(), 2);

    let advance = controller.advance(Tick(45_812)).unwrap();
    assert!(advance.commands.is_empty());
    assert!(advance.due.is_empty());
    assert!(!advance.retry);
    assert_eq!(controller.pending(), 2);
    assert_eq!(controller.next_wake(), Some(Tick(65_812)));

    let advance = controller.advance(Tick(65_812)).unwrap();
    assert!(advance.commands.is_empty());
    assert!(!advance.retry);
    assert_eq!(advance.due, vec![(TargetRequestId(3), payload_b.clone())]);
    assert_eq!(controller.pending(), 1);
    assert_eq!(controller.next_wake(), Some(Tick(7_785_840)));

    controller.begin_drain(Tick(65_812)).unwrap();
    let advance = controller.advance(Tick(65_812)).unwrap();
    assert!(advance.due.is_empty());
    assert_eq!(
        advance.commands,
        vec![PreparedCommand {
            command: Command::Write {
                bank: Bank(0),
                row: Row(0),
            },
            issue_at: Tick(65_812),
        }]
    );
    assert_eq!(controller.pending(), 1);
    assert_eq!(controller.next_wake(), Some(Tick(83_304)));

    let advance = controller.advance(Tick(83_304)).unwrap();
    assert!(advance.commands.is_empty());
    assert!(advance.due.is_empty());
    assert_eq!(controller.pending(), 0);
    assert_eq!(controller.next_wake(), Some(Tick(7_785_840)));
}

#[test]
fn constructor_rejects_unrepresentable_read_response_latency() {
    let error = Controller::<u8>::new(
        config(),
        ControllerSettings {
            frontend_latency: Tick(u64::MAX),
            backend_latency: Tick(10_000),
            ..settings()
        },
        Tick(0),
    )
    .err()
    .expect("unrepresentable read response latency must be rejected");
    assert!(
        error.contains("response latency"),
        "unexpected rejection: {error}"
    );
}

#[test]
fn nonforwarded_read_rejects_impossible_response_tick_before_commit() {
    let mut controller = Controller::<u8>::new(config(), settings(), Tick(0)).unwrap();
    controller
        .admit_write(Tick(0), PhysicalAddress(0), 8)
        .unwrap()
        .expect("write should be admitted")
        .commit(TargetRequestId(0), 0u8);

    let pending = controller.pending();
    let wake = controller.next_wake();
    let now = Tick(u64::MAX - 20_000);
    assert!(matches!(
        controller.admit_read(now, PhysicalAddress(8_192), 8),
        Err(AdmissionError::Overflow)
    ));
    assert_eq!(controller.pending(), pending);
    assert_eq!(controller.next_wake(), wake);

    controller
        .admit_read(now, PhysicalAddress(0), 8)
        .unwrap()
        .expect("fully forwarded read only needs frontend latency")
        .commit(TargetRequestId(1), 1u8);
    assert_eq!(controller.pending(), pending + 1);
}

#[test]
fn burst_tick_overflow_leaves_the_scheduled_request_unissued() {
    for direction in [Direction::Read, Direction::Write] {
        let issue = Tick(10_000);
        let queued = || {
            let mut controller = Controller::new(config(), settings(), Tick(0)).unwrap();
            match direction {
                Direction::Read => controller
                    .admit_read(issue, PhysicalAddress(0), 8)
                    .unwrap()
                    .unwrap()
                    .commit(TargetRequestId(0), 0u8),
                Direction::Write => {
                    controller
                        .admit_write(Tick(0), PhysicalAddress(0), 8)
                        .unwrap()
                        .unwrap()
                        .commit(TargetRequestId(0), 0u8);
                    assert_eq!(
                        controller.advance(issue).unwrap().due,
                        [(TargetRequestId(0), 0)]
                    );
                    controller.begin_drain(issue).unwrap();
                }
            }
            controller
        };
        let mut baseline = queued();
        let commands = baseline.advance(issue).unwrap().commands;
        let wait = baseline.statistics().wait_ticks;
        let service = baseline.statistics().service_ticks;
        assert!(wait > 0 && service > 0);
        for (extra_wait, extra_service, expected) in [
            (1, 0, "DRAM wait tick counter overflow"),
            (0, 1, "DRAM service tick counter overflow"),
        ] {
            let mut controller = queued();
            controller.state.stats.wait_ticks = u64::MAX - wait + extra_wait;
            controller.state.stats.service_ticks = u64::MAX - service + extra_service;
            let before = serde_json::to_value(controller.statistics()).unwrap();
            let error = controller.advance(issue).err().expect("counter overflow");
            assert_eq!(error, expected);
            assert_eq!(
                serde_json::to_value(controller.statistics()).unwrap(),
                before
            );
            assert_eq!(controller.next_wake(), Some(issue));
            assert_eq!(
                controller.state.read_queue.len() + controller.state.write_queue.len(),
                1
            );
            controller.state.stats.wait_ticks -= extra_wait;
            controller.state.stats.service_ticks -= extra_service;
            let issued = controller.advance(issue).unwrap();
            assert_eq!(issued.commands, commands);
            assert!(issued.due.is_empty());
            assert_eq!(controller.statistics().wait_ticks, u64::MAX);
            assert_eq!(controller.statistics().service_ticks, u64::MAX);
        }
    }
}

#[test]
fn scheduled_read_response_overflow_keeps_request_and_device_legality() {
    let start = Tick(u64::MAX - 7_800_000);
    let now = Tick(u64::MAX - 50_000);
    let mut controller = Controller::<u8>::new(config(), settings(), start).unwrap();

    controller
        .admit_read(start, PhysicalAddress(0), 8)
        .unwrap()
        .expect("read should be admitted")
        .commit(TargetRequestId(0), 0u8);
    controller.advance(start).unwrap();
    controller.advance(Tick(start.0 + 65_812)).unwrap();

    controller
        .admit_read(now, PhysicalAddress(131_072), 8)
        .unwrap()
        .expect("minimum device read latency plus response latency still fits")
        .commit(TargetRequestId(1), 1u8);

    let burst = Burst {
        bank: Bank(0),
        row: Row(1),
        direction: Direction::Read,
    };
    let legality = controller
        .device
        .bank_preparation(burst, now, now)
        .expect("row one should be a legal candidate after precharging");

    let error = controller
        .advance(now)
        .err()
        .expect("column scheduling must overflow the host response tick");
    assert!(error.contains("overflow"), "unexpected error: {error}");

    assert_eq!(controller.state.read_queue.len(), 1);
    assert_eq!(
        controller
            .device
            .bank_preparation(burst, now, now)
            .expect("failed preparation must not disturb the device"),
        legality
    );
}

#[test]
fn busy_read_refresh_two_sources_emits_expected_sequence() {
    let mut controller = Controller::new(config(), settings(), Tick(0)).unwrap();
    let payload0 = ResponseResult::ReadData([0x31; 8].into());
    let payload1 = ResponseResult::ReadData([0x72; 8].into());
    let arrivals = [
        (
            Tick(7_780_000),
            TargetRequestId(0),
            PhysicalAddress(0),
            payload0.clone(),
        ),
        (
            Tick(7_800_000),
            TargetRequestId(1),
            PhysicalAddress(0x2000),
            payload1.clone(),
        ),
    ];
    let end = Tick(15_935_840);
    let mut next_arrival = 0;
    let mut last_tick = Tick(0);
    let mut advance_ticks = Vec::new();
    let mut commands = Vec::new();
    let mut responses = Vec::new();

    loop {
        let wake = controller.next_wake();
        let arrival = arrivals.get(next_arrival).cloned();
        let admit_now = match arrival {
            Some((tick, ..)) => tick.0 <= end.0 && wake.is_none_or(|wake| tick.0 < wake.0),
            None => false,
        };
        if admit_now {
            let (tick, id, address, payload) = arrival.expect("arrival was checked");
            assert!(
                tick.0 >= last_tick.0,
                "arrival must not precede the advanced controller time"
            );
            controller
                .admit_read(tick, address, 8)
                .unwrap()
                .expect("busy-read request should be admitted")
                .commit(id, payload);
            next_arrival += 1;
            continue;
        }
        match wake {
            Some(tick) if tick.0 <= end.0 => {
                assert!(
                    tick.0 >= last_tick.0,
                    "controller time must advance monotonically"
                );
                let advance = controller.advance(tick).unwrap();
                last_tick = tick;
                advance_ticks.push(tick);
                commands.extend(advance.commands);
                responses.extend(
                    advance
                        .due
                        .into_iter()
                        .map(|(id, payload)| (tick, id, payload)),
                );
            }
            _ => break,
        }
    }

    assert_eq!(
        advance_ticks,
        vec![
            Tick(7_780_000),
            Tick(7_785_840),
            Tick(7_800_000),
            Tick(7_811_652),
            Tick(7_831_652),
            Tick(8_176_160),
            Tick(8_207_812),
            Tick(8_227_812),
            Tick(15_571_680),
            Tick(15_935_840),
        ]
    );
    assert_eq!(
        commands,
        vec![
            PreparedCommand {
                command: Command::Activate {
                    bank: Bank(0),
                    row: Row(0),
                },
                issue_at: Tick(7_780_000),
            },
            PreparedCommand {
                command: Command::Read {
                    bank: Bank(0),
                    row: Row(0),
                },
                issue_at: Tick(7_794_160),
            },
            PreparedCommand {
                command: Command::PrechargeAll,
                issue_at: Tick(7_812_000),
            },
            PreparedCommand {
                command: Command::Refresh,
                issue_at: Tick(7_826_160),
            },
            PreparedCommand {
                command: Command::Activate {
                    bank: Bank(1),
                    row: Row(0),
                },
                issue_at: Tick(8_176_160),
            },
            PreparedCommand {
                command: Command::Read {
                    bank: Bank(1),
                    row: Row(0),
                },
                issue_at: Tick(8_190_320),
            },
            PreparedCommand {
                command: Command::PrechargeAll,
                issue_at: Tick(15_571_680),
            },
            PreparedCommand {
                command: Command::Refresh,
                issue_at: Tick(15_585_840),
            },
        ]
    );
    assert_eq!(
        responses,
        vec![
            (Tick(7_831_652), TargetRequestId(0), payload0),
            (Tick(8_227_812), TargetRequestId(1), payload1),
        ]
    );
    assert_eq!(controller.pending(), 0);
    assert_eq!(controller.next_wake(), Some(Tick(23_357_520)));
}

#[test]
fn drained_checkpoint_rejects_inconsistent_request_and_burst_accounting() {
    let mut source = Controller::new(config(), settings(), Tick(0)).unwrap();
    source
        .admit_read(Tick(0), PhysicalAddress(60), 8)
        .unwrap()
        .unwrap()
        .commit(TargetRequestId(0), ());
    let advance = source.advance(Tick(1_000_000)).unwrap();
    assert_eq!(advance.due, [(TargetRequestId(0), ())]);
    let mut target = Controller::<()>::new(config(), settings(), Tick(0)).unwrap();
    let mutations: [fn(&mut ControllerCheckpoint); 12] = [
        |s| s.stats.completed = 0,
        |s| s.stats.reads = 0,
        |s| s.next_seq -= 1,
        |s| s.stats.row_hits += 1,
        |s| s.stats.peak_read_buffer = 0,
        |s| s.stats.peak_read_buffer = 3,
        |s| s.stats.peak_write_buffer = 1,
        |s| {
            let peak = settings().read_buffer.get() as u64 + 1;
            s.next_seq += peak - s.stats.read_bursts;
            s.stats.row_hits += peak - s.stats.read_bursts;
            s.stats.read_bursts = peak;
            s.stats.peak_read_buffer = peak;
        },
        |s| {
            let peak = settings().write_buffer.get() as u64 + 1;
            s.stats.writes = peak;
            s.stats.completed += peak;
            s.next_seq += peak;
            s.stats.row_hits += peak;
            s.stats.write_bursts = peak;
            s.stats.peak_write_buffer = peak;
        },
        |s| s.stats.writes = u64::MAX,
        |s| s.stats.row_misses = u64::MAX,
        |s| s.stats.write_bursts = u64::MAX,
    ];
    for (index, mutate) in mutations.into_iter().enumerate() {
        let mut saved = source.save().unwrap();
        mutate(&mut saved);
        assert!(
            target
                .restore(saved, || panic!("invalid timing applied RAM contents"))
                .is_err(),
            "accepted mutation {index}"
        );
        assert_eq!(target.statistics().completed, 0);
    }
    target.restore(source.save().unwrap(), || Ok(())).unwrap();
    assert_eq!(target.statistics().completed, 1);
    assert_eq!(target.statistics().read_bursts, 2);
    assert_eq!(target.next_wake(), source.next_wake());
}
