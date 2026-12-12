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

    let bank0 = device
        .candidate(read(0, 0), Tick(50_000), Tick(50_000))
        .unwrap();
    let bank1 = device
        .candidate(read(1, 0), Tick(50_000), Tick(50_000))
        .unwrap();
    assert_eq!(bank0.column_allowed_at, Tick(51_000));
    assert_eq!(bank1.column_allowed_at, Tick(49_332));

    let forward = [read(0, 0), read(1, 0)];
    assert_eq!(
        choose(&device, Tick(50_000), Tick(50_000), &forward),
        Ok(Some(1))
    );

    let reversed = [read(1, 0), read(0, 0)];
    assert_eq!(
        choose(&device, Tick(50_000), Tick(50_000), &reversed),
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
    assert_eq!(choose(&device, Tick(0), Tick(20_000), &bursts), Ok(Some(0)));
    let invalid = [bursts[0], read(16, 1)];
    assert!(choose(&device, Tick(0), Tick(20_000), &invalid).is_err());
}
