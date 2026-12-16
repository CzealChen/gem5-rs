use super::*;
use crate::address::PhysicalAddress;
use crate::memory::dram::timing::{Command, CommandOutcome, Direction, PreparedCommand};
use crate::memory::dram::{Bank, Config, Row};

fn device() -> Device {
    let config = Config::ddr4_2400_8x8(
        PhysicalAddress(0)..PhysicalAddress(1 << 20),
        1_000_000_000_000,
    )
    .unwrap();
    Device::new(&config)
}

fn read(bank: u32, row: u64) -> Burst {
    Burst {
        bank: Bank(bank),
        row: Row(row),
        direction: Direction::Read,
    }
}

#[test]
fn seamless_row_hit_breaks_ahead_of_earlier_prepped_hit() {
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
        device.commit(
            Command::Read {
                bank: Bank(0),
                row: Row(0),
            },
            Tick(46_000),
        ),
        Ok(CommandOutcome::ReadReadyAt(Tick(63_492)))
    );

    let bank0 = device.row_hit_at(read(0, 0)).unwrap();
    let bank1 = device.row_hit_at(read(1, 0)).unwrap();
    assert_eq!(bank0, Some(Tick(51_000)));
    assert_eq!(bank1, Some(Tick(49_332)));

    let forward = [read(0, 0), read(1, 0)];
    assert_eq!(
        choose(&device, Tick(50_000), Tick(50_000), forward),
        Ok(Some(1))
    );

    let reversed = [read(1, 0), read(0, 0)];
    assert_eq!(
        choose(&device, Tick(50_000), Tick(50_000), reversed),
        Ok(Some(0))
    );

    let plan = device
        .prepare_burst(forward[1], Tick(50_000), Tick(50_000))
        .unwrap();
    assert_eq!(
        plan.commands().collect::<Vec<PreparedCommand>>(),
        vec![PreparedCommand {
            command: Command::Read {
                bank: Bank(1),
                row: Row(0),
            },
            issue_at: Tick(50_000),
        }]
    );
    assert_eq!(plan.completion_at(), Tick(67_492));
    plan.commit();
}

#[test]
fn tied_banks_preserve_queue_order_across_repeated_rows() {
    let device = device();
    let bursts = [read(15, 1), read(0, 0), read(15, 0), read(3, 2)];
    assert_eq!(choose(&device, Tick(0), Tick(20_000), bursts), Ok(Some(0)));
    let invalid = [bursts[0], read(16, 1)];
    assert!(choose(&device, Tick(0), Tick(20_000), invalid).is_err());
}

#[test]
fn ready_row_hit_does_not_require_time_for_an_unissued_precharge() {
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
    let now = Tick(u64::MAX - 17_492);
    let hit = read(0, 0);
    assert_eq!(choose(&device, now, now, [read(0, 1), hit]), Ok(Some(1)));
    let plan = device.prepare_burst(hit, now, now).unwrap();
    assert_eq!(plan.completion_at(), Tick(u64::MAX));
    assert_eq!(plan.commands().count(), 1);
}

#[test]
fn a_cold_bank_can_be_selected_before_the_first_rcd_interval() {
    let mut device = device();
    let cold = read(0, 0);
    assert_eq!(
        choose(&device, Tick(0), Tick(0), [cold, read(1, 0)]),
        Ok(Some(0))
    );
    let plan = device.prepare_burst(cold, Tick(0), Tick(0)).unwrap();
    assert_eq!(plan.completion_at(), Tick(31_652));
    assert_eq!(plan.commands().count(), 2);
}

#[test]
fn delayed_activation_cannot_hide_before_the_first_column_window() {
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
    let candidates = [read(0, 0), read(1, 0)];
    let preparation = device
        .bank_preparation(candidates[1], Tick(0), Tick(0))
        .unwrap();
    assert_eq!(preparation.activate_at, Tick(3_332));
    assert!(!preparation.hidden_prep);
    assert_eq!(choose(&device, Tick(0), Tick(0), candidates), Ok(Some(0)));
}

#[test]
fn wrapped_queue_selection_uses_logical_order_and_validates_late_candidates() {
    let mut device = device();
    device
        .commit(
            Command::Activate {
                bank: Bank(1),
                row: Row(0),
            },
            Tick(0),
        )
        .unwrap();
    let mut queue = std::collections::VecDeque::from([read(2, 0), read(0, 0), read(1, 0)]);
    queue.pop_front();
    queue.push_back(read(1, 0));
    assert_eq!(
        choose(&device, Tick(20_000), Tick(20_000), queue.iter().copied()),
        Ok(Some(1))
    );
    queue[2] = read(16, 0);
    assert!(choose(&device, Tick(20_000), Tick(20_000), queue.iter().copied()).is_err());
}

#[test]
fn fcfs_keeps_queue_order_when_a_later_row_hit_is_seamless() {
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
    let candidates = [read(0, 1), read(0, 0)];
    assert_eq!(
        choose(&device, Tick(20_000), Tick(20_000), candidates),
        Ok(Some(1))
    );
    assert_eq!(
        choose_with_policy(
            &device,
            Tick(20_000),
            Tick(20_000),
            candidates,
            SchedulerPolicy::Fcfs,
        ),
        Ok(Some(0))
    );
}
