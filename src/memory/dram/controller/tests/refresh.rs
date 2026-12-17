use super::*;

#[test]
fn busy_writes_straddle_first_refresh_and_pending_write_finishes_once_afterwards() {
    let config = config();
    let timing = config.snapshot().timing;
    let settings = settings();
    let mut controller = Controller::<u8>::new(config, settings, Tick(0)).unwrap();
    let admitted_at = Tick(7_780_000);
    for (id, address) in [(0u64, 0u64), (1, 64), (2, 128)] {
        controller
            .admit_write(admitted_at, PhysicalAddress(address), 64)
            .unwrap()
            .expect("pre-refresh write should be admitted")
            .commit(TargetRequestId(id), id as u8);
    }

    let mut commands = Vec::new();
    let mut completions = Vec::new();

    let expected_host_ack = Tick(admitted_at.0 + settings.frontend_latency.0);
    let before_ack = controller.advance(Tick(expected_host_ack.0 - 1)).unwrap();
    assert!(!before_ack.retry);
    assert!(before_ack.due.is_empty());
    commands.extend(before_ack.commands);

    let at_ack = controller.advance(expected_host_ack).unwrap();
    assert!(!at_ack.retry);
    assert_eq!(
        at_ack.due,
        vec![
            (TargetRequestId(0), 0u8),
            (TargetRequestId(1), 1u8),
            (TargetRequestId(2), 2u8),
        ]
    );
    assert!(controller.pending() > 0);
    commands.extend(at_ack.commands);
    completions.extend(at_ack.due);

    let pending_at = Tick(7_900_000);
    let pre_advance = controller.advance(pending_at).unwrap();
    assert!(!pre_advance.retry);
    assert!(pre_advance.due.is_empty());
    commands.extend(pre_advance.commands);
    assert!(controller.pending() > 0);

    controller
        .admit_write(pending_at, PhysicalAddress(192), 64)
        .unwrap()
        .expect("write during refresh should be admitted")
        .commit(TargetRequestId(3), 3);
    controller.begin_drain(pending_at).unwrap();

    let queued = controller.advance(pending_at).unwrap();
    assert!(queued.commands.is_empty());
    assert!(queued.due.is_empty());
    assert!(!queued.retry);
    assert!(controller.pending() > 0);

    let mut drained_at = None;
    let mut iterations = 0;
    while controller.pending() > 0 {
        iterations += 1;
        assert!(iterations <= 64, "controller must finish in bounded events");
        let wake = controller.next_wake().expect("remaining work must wake");
        let advance = controller.advance(wake).unwrap();
        assert!(!advance.retry);
        commands.extend(advance.commands);
        for (id, payload) in advance.due {
            if id == TargetRequestId(3) {
                assert!(
                    controller.pending() > 0,
                    "write ACK must precede physical data end"
                );
            }
            completions.push((id, payload));
        }
        if controller.pending() == 0 {
            drained_at = Some(wake);
        }
    }

    let refreshes: Vec<Tick> = commands
        .iter()
        .filter_map(|command| match command.command {
            Command::Refresh { rank: RankSlot(0) } => Some(command.issue_at),
            _ => None,
        })
        .collect();
    assert_eq!(refreshes.len(), 1, "first refresh must occur exactly once");
    let refresh_at = refreshes[0];
    let refresh_done = Tick(refresh_at.0 + timing.t_rfc.0);
    let refresh_due = Tick(timing.t_refi.0 - timing.t_rp.0);
    assert!(refresh_at >= refresh_due);

    let precharges: Vec<Tick> = commands
        .iter()
        .filter_map(|command| match command.command {
            Command::PrechargeAll { rank: RankSlot(0) } => Some(command.issue_at),
            _ => None,
        })
        .collect();
    assert_eq!(precharges.len(), 1);
    let precharge_at = precharges[0];
    assert!(Tick(precharge_at.0 + timing.t_rp.0) <= refresh_at);

    let writes: Vec<(Tick, Bank, Row)> = commands
        .iter()
        .filter_map(|command| match command.command {
            Command::Write { bank, row } => Some((command.issue_at, bank, row)),
            _ => None,
        })
        .collect();
    let before: Vec<(Tick, Bank, Row)> = writes
        .iter()
        .copied()
        .filter(|(at, _, _)| *at < refresh_at)
        .collect();
    let after: Vec<(Tick, Bank, Row)> = writes
        .iter()
        .copied()
        .filter(|(at, _, _)| *at >= refresh_done)
        .collect();
    assert_eq!(before.len(), 3);
    assert_eq!(after.len(), 1);

    let last_pre = before.iter().map(|(at, _, _)| *at).max().unwrap();
    let last_pre_data_end = Tick(last_pre.0 + timing.t_cwl.0 + timing.t_burst.0);
    assert!(
        expected_host_ack < last_pre_data_end,
        "pre-refresh WriteAck must precede physical data end"
    );
    assert!(Tick(last_pre_data_end.0 + timing.t_wr.0) <= precharge_at);

    for command in &commands {
        if matches!(
            command.command,
            Command::Read { .. } | Command::Write { .. }
        ) {
            assert!(
                !(command.issue_at >= refresh_at && command.issue_at < refresh_done),
                "no column may issue during tRFC"
            );
        }
    }

    let (post_at, post_bank, post_row) = after[0];
    let post_activate = commands
        .iter()
        .filter_map(|command| match command.command {
            Command::Activate { bank, row } => Some((command.issue_at, bank, row)),
            _ => None,
        })
        .filter(|(at, bank, row)| {
            *at >= refresh_done && *bank == post_bank && *row == post_row && *at <= post_at
        })
        .map(|(at, _, _)| at)
        .max()
        .expect("post-refresh write must activate its row first");
    assert!(post_activate >= refresh_done);
    assert!(Tick(post_activate.0 + timing.t_rcd.0) <= post_at);

    let post_data_end = Tick(post_at.0 + timing.t_cwl.0 + timing.t_burst.0);
    assert_eq!(
        drained_at,
        Some(post_data_end),
        "final write must remain pending until its physical data end"
    );

    assert_eq!(
        completions,
        vec![
            (TargetRequestId(0), 0u8),
            (TargetRequestId(1), 1u8),
            (TargetRequestId(2), 2u8),
            (TargetRequestId(3), 3u8),
        ]
    );
}
