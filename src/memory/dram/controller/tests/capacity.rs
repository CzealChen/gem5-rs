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

#[test]
fn write_batch_threshold_is_strict_and_handles_the_full_switch_range() {
    for (minimum, expected) in [(0, 2), (1, 3), (2, 3), (usize::MAX, 3)] {
        let mut controller = Controller::new(
            config(),
            ControllerSettings {
                min_writes_per_switch: minimum,
                ..settings()
            },
            Tick(0),
        )
        .unwrap();
        for id in 0..3 {
            controller
                .admit_write(Tick(0), PhysicalAddress(id * 8192), 8)
                .unwrap()
                .unwrap()
                .commit(TargetRequestId(id), ());
        }
        let advance = controller.advance(Tick(60_000)).unwrap();
        assert_eq!(advance.due.len(), 3);
        assert_eq!(controller.statistics().write_bursts, expected);
        assert_eq!(controller.pending(), (3 - expected) as usize);
        controller.begin_drain(Tick(60_000)).unwrap();
        let drain = controller.advance(Tick(200_000)).unwrap();
        assert!(drain.due.is_empty());
        assert_eq!(controller.statistics().write_bursts, 3);
        assert_eq!(controller.pending(), 0);
    }
}

#[test]
fn delayed_retry_does_not_extend_a_low_watermark_write_batch() {
    let run = |stepped: bool| {
        let mut controller = Controller::new(
            config(),
            ControllerSettings {
                min_writes_per_switch: 0,
                ..settings()
            },
            Tick(0),
        )
        .unwrap();
        controller
            .admit_write(Tick(0), PhysicalAddress(0), 128)
            .unwrap()
            .unwrap()
            .commit(TargetRequestId(0), ());
        assert!(
            controller
                .admit_write(Tick(0), PhysicalAddress(4096), 192)
                .unwrap()
                .is_none()
        );
        let advance_to = |controller: &mut Controller<()>, end: Tick| {
            let mut retries = 0;
            let mut commands = Vec::new();
            let mut completions = Vec::new();
            loop {
                let at = if stepped {
                    controller.next_wake().unwrap().min(end)
                } else {
                    end
                };
                let advance = controller.advance(at).unwrap();
                commands.extend(advance.commands);
                completions.extend(advance.due);
                retries += usize::from(advance.retry);
                if at == end {
                    break;
                }
                assert!(controller.next_wake().unwrap() > at);
            }
            (commands, completions, retries)
        };
        let end = Tick(100_000);
        let (before, completions, retries) = advance_to(&mut controller, end);
        assert_eq!(completions, vec![(TargetRequestId(0), ())]);
        assert_eq!(retries, 1);
        assert_eq!(controller.statistics().write_bursts, 1);
        assert_eq!(controller.pending(), 1);
        controller
            .admit_write(end, PhysicalAddress(4096), 192)
            .unwrap()
            .unwrap()
            .commit(TargetRequestId(1), ());
        controller.begin_drain(end).unwrap();
        let (after, completions, retries) = advance_to(&mut controller, Tick(500_000));
        assert_eq!(completions, vec![(TargetRequestId(1), ())]);
        assert_eq!(retries, 0);
        assert_eq!(controller.statistics().write_bursts, 5);
        assert_eq!(controller.pending(), 0);
        (before, after)
    };
    assert_eq!(run(true), run(false));
}
