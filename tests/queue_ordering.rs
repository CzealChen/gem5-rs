use gem5rs::clock::Tick;
use gem5rs::sim::Queue;
use std::collections::BTreeMap;

#[test]
fn checkpoint_restores_the_phase_and_fifo_across_processes() {
    const INPUT: &str = "GEM5RS_QUEUE_CHECKPOINT";
    let mut queue = if let Ok(saved) = std::env::var(INPUT) {
        let restored: Queue<u64> = serde_json::from_str(&saved).unwrap();
        assert_eq!(serde_json::to_string(&restored).unwrap(), saved);
        restored
    } else {
        let mut queue = Queue::new();
        for (tick, phase, value) in [(9, 0, 4), (5, 2, 0), (5, 3, 3)] {
            queue.schedule(Tick(tick), phase, value).unwrap();
        }
        assert_eq!(queue.pop(), Some((Tick(5), 0)));
        queue.schedule(Tick(5), 2, 1).unwrap();
        queue.schedule(Tick(8), 0, 5).unwrap();
        queue.schedule(Tick(5), 2, 2).unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", std::thread::current().name().unwrap()])
            .env(INPUT, serde_json::to_string(&queue).unwrap())
            .status()
            .unwrap();
        assert!(status.success());
        queue
    };
    assert_eq!(queue.now(), Tick(5));
    assert!(queue.schedule(Tick(5), 1, 99).is_err());
    queue.schedule_after(Tick(0), 2, 6).unwrap();
    for (tick, value) in [(5, 1), (5, 2), (5, 6), (5, 3), (8, 5), (9, 4)] {
        assert_eq!(queue.pop(), Some((Tick(tick), value)));
    }
    assert!(queue.is_empty());
}

#[test]
fn checkpoint_rejects_invalid_time_and_preserves_sequence_exhaustion() {
    let mut queue = Queue::new();
    queue.schedule(Tick(4), 2, 0_u64).unwrap();
    queue.schedule(Tick(4), 3, 1).unwrap();
    queue.pop().unwrap();
    let state = serde_json::to_value(&queue).unwrap();
    for (field, value) in [
        ("now", 5),
        ("phase", 4),
        ("next_sequence", 0),
        ("next_sequence", 1),
    ] {
        let mut corrupt = state.clone();
        corrupt[field] = value.into();
        assert!(serde_json::from_value::<Queue<u64>>(corrupt).is_err());
    }
    let mut last = state;
    last["next_sequence"] = u64::MAX.into();
    let mut restored: Queue<u64> = serde_json::from_value(last).unwrap();
    assert!(restored.schedule(Tick(5), 0, 2).is_err());
    assert_eq!(restored.pop(), Some((Tick(4), 1)));
    let empty = serde_json::to_vec(&restored).unwrap();
    let mut restored: Queue<u64> = serde_json::from_slice(&empty).unwrap();
    assert_eq!(restored.now(), Tick(4));
    assert!(restored.is_empty());
    assert!(restored.schedule(Tick(5), 0, 3).is_err());
}

#[test]
fn interleaved_scheduling_preserves_tick_phase_and_fifo_across_large_backlogs() {
    let mut queue = Queue::new();
    let mut expected = BTreeMap::new();
    let mut sequence = 0u64;
    for id in 0..512u64 {
        let tick = (id * 73) % 997;
        let phase = (id % 4) as u8;
        queue.schedule(Tick(tick), phase, id).unwrap();
        expected.insert((tick, phase, sequence), id);
        sequence += 1;
    }
    for step in 0..1024u64 {
        if step.is_multiple_of(127) {
            queue = serde_json::from_slice(&serde_json::to_vec(&queue).unwrap()).unwrap();
        }
        let ((tick, phase, _), id) = expected.pop_first().unwrap();
        assert_eq!(queue.pop(), Some((Tick(tick), id)));
        assert_eq!(queue.now(), Tick(tick));
        if step < 512 {
            let delay = (step * 29) % 13;
            let next_phase = if delay == 0 { phase } else { (step % 4) as u8 };
            queue
                .schedule(Tick(tick + delay), next_phase, sequence)
                .unwrap();
            expected.insert((tick + delay, next_phase, sequence), sequence);
            sequence += 1;
        }
    }
    assert!(expected.is_empty());
    assert!(queue.is_empty());
    assert_eq!(queue.pop(), None);
}
