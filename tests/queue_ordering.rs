use gem5rs::clock::Tick;
use gem5rs::sim::Queue;
use std::collections::BTreeMap;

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
