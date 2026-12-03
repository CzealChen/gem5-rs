use gem5rs::{boot_stats::BootStats, machine::Privilege, memory::Layers};

#[test]
fn milestones_require_the_matching_entry_and_privilege_and_are_recorded_once() {
    let stats = BootStats::new(0x8000, 0xa000);
    let layers = Layers::new();
    stats.retired(0x8000, 0x13, Privilege::Machine);
    stats.capture(4, &layers);
    stats.retired(0xa000, 0x13, Privilege::Machine);
    stats.retired(0x8004, 0x30200073, Privilege::Supervisor);
    stats.retired(0xa000, 0x13, Privilege::Supervisor);
    stats.capture(14, &layers);
    stats.retired(0xa000, 0x13, Privilege::Supervisor);
    stats.retired(0xa004, 0x10200073, Privilege::User);
    stats.retired(0x1000, 0x13, Privilege::User);
    stats.capture(20, &layers);
    let report = serde_json::to_value(stats.finish(24, &layers)).unwrap();
    assert_eq!(report["milestones"]["payload"]["tick"], 14);
    assert_eq!(report["milestones"]["user"]["retired"], 7);
    assert_eq!(report["retired"]["machine"], 3);
    assert_eq!(report["retired"]["supervisor"], 3);
    assert_eq!(report["retired"]["user"], 1);
    assert_eq!(report["returns"], 2);
}
