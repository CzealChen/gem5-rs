use super::*;

#[test]
fn qos_priorities_select_the_highest_priority_read_first() {
    let mut controller = Controller::new(
        config().with_qos_priorities(2).unwrap(),
        settings(),
        Tick(0),
    )
    .unwrap();
    controller
        .admit_read_with_requestor(
            Tick(0),
            PhysicalAddress(0),
            8,
            QosPriority(0),
            RequestorId(0),
        )
        .unwrap()
        .unwrap()
        .commit(TargetRequestId(0), 0);
    controller
        .admit_read_with_requestor(
            Tick(0),
            PhysicalAddress(128 * 64),
            8,
            QosPriority(1),
            RequestorId(0),
        )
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
            default_priority: QosPriority(0),
            requestor_priorities: vec![(RequestorId(2), QosPriority(1))],
        })
        .unwrap();
    let mut controller = Controller::<u8>::new(config, settings(), Tick(0)).unwrap();
    controller
        .admit_read_with_requestor(
            Tick(0),
            PhysicalAddress(0),
            8,
            QosPriority(0),
            RequestorId(1),
        )
        .unwrap()
        .unwrap()
        .commit(TargetRequestId(0), 0);
    controller
        .admit_read_with_requestor(
            Tick(0),
            PhysicalAddress(128 * 64),
            8,
            QosPriority(0),
            RequestorId(2),
        )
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
