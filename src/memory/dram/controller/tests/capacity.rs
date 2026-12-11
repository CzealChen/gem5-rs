use super::*;

#[test]
fn failed_write_retry_rearms_until_two_slots_release_then_completes_once() {
    let config = config();
    let timing = config.snapshot().timing;
    let mut controller = Controller::<u8>::new(config, settings(), Tick(0)).unwrap();
    controller
        .admit_write(Tick(0), PhysicalAddress(0), 256)
        .unwrap()
        .expect("four-burst write should fit the write buffer")
        .commit(TargetRequestId(0), 0);

    let pending = controller.pending();
    let wake = controller.next_wake();
    assert!(
        controller
            .admit_write(Tick(0), PhysicalAddress(4_096), 128)
            .unwrap()
            .is_none()
    );
    assert_eq!(controller.pending(), pending);
    assert_eq!(controller.next_wake(), wake);

    let mut commands = Vec::new();
    let advance = controller.advance(Tick(0)).unwrap();
    assert!(advance.retry, "first scheduled write frees one buffer slot");
    assert!(advance.due.is_empty());
    assert_eq!(controller.pending(), pending);
    commands.extend(advance.commands);

    let pending_after_first_schedule = controller.pending();
    let wake_after_first_schedule = controller.next_wake();
    assert!(
        controller
            .admit_write(Tick(0), PhysicalAddress(4_096), 128)
            .unwrap()
            .is_none()
    );
    assert_eq!(controller.pending(), pending_after_first_schedule);
    assert_eq!(controller.next_wake(), wake_after_first_schedule);

    let second_schedule = controller.next_wake().expect("queued writes must wake");
    let advance = controller.advance(second_schedule).unwrap();
    assert!(
        advance.retry,
        "second scheduled write frees the second slot"
    );
    assert!(advance.due.is_empty());
    commands.extend(advance.commands);

    let pending_before_accept = controller.pending();
    controller
        .admit_write(second_schedule, PhysicalAddress(4_096), 128)
        .unwrap()
        .expect("two free slots must admit the blocked write")
        .commit(TargetRequestId(1), 1);
    assert_eq!(controller.pending(), pending_before_accept + 3);

    controller.begin_drain(second_schedule).unwrap();

    let mut completions = Vec::new();
    let mut drained_at = None;
    let mut iterations = 0;
    while controller.pending() > 0 {
        iterations += 1;
        assert!(iterations <= 64, "controller must finish in bounded events");
        let wake = controller.next_wake().expect("remaining work must wake");
        let advance = controller.advance(wake).unwrap();
        assert!(!advance.retry, "no request remains blocked");
        commands.extend(advance.commands);
        completions.extend(advance.due);
        if controller.pending() == 0 {
            drained_at = Some(wake);
        }
    }

    let writes: Vec<Tick> = commands
        .iter()
        .filter_map(|command| match command.command {
            Command::Write { .. } => Some(command.issue_at),
            _ => None,
        })
        .collect();
    assert_eq!(
        writes.len(),
        6,
        "both admitted writes issue six WR commands"
    );
    let final_data_end = Tick(
        writes
            .iter()
            .map(|at| at.0)
            .max()
            .expect("write commands must remain")
            + timing.t_cwl.0
            + timing.t_burst.0,
    );
    assert_eq!(
        drained_at,
        Some(final_data_end),
        "pending must persist until the final write data end"
    );
    assert_eq!(
        completions,
        vec![(TargetRequestId(0), 0u8), (TargetRequestId(1), 1u8)]
    );
}
