use super::*;

#[test]
fn multi_rank_controller_schedules_requests_to_the_decoded_rank() {
    let config = config().with_ranks(2).unwrap();
    let mut controller = Controller::new(config, settings(), Tick(0)).unwrap();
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
fn multiple_channels_schedule_bursts_independently() {
    let config = config().with_channels(2).unwrap();
    let mut controller = Controller::new(config, settings(), Tick(0)).unwrap();
    for (id, address) in [(0u64, 0u64), (1, 16 * 128 * 64)] {
        controller
            .admit_read(Tick(0), PhysicalAddress(address), 8)
            .unwrap()
            .unwrap()
            .commit(TargetRequestId(id), id as u8);
    }
    let advance = controller.advance(Tick(0)).unwrap();
    let activated = advance
        .commands
        .iter()
        .filter_map(|command| match command.command {
            Command::Activate { bank, .. } => Some(bank),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert!(activated.contains(&Bank(0)));
    assert!(activated.contains(&Bank(16)));
}
