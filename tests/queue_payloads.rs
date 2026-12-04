use gem5rs::clock::Tick;
use gem5rs::sim::{Queue, StopReason};
use std::cell::RefCell;
use std::rc::Rc;

struct Payload {
    id: u8,
    bytes: [u8; 256],
    dropped: Rc<RefCell<Vec<u8>>>,
}

impl Drop for Payload {
    fn drop(&mut self) {
        self.dropped.borrow_mut().push(self.id);
    }
}

#[test]
fn owned_payloads_survive_reuse_and_budget_stops_without_duplicate_drops() {
    let dropped = Rc::new(RefCell::new(Vec::new()));
    let payload = |id| Payload {
        id,
        bytes: [id; 256],
        dropped: Rc::clone(&dropped),
    };
    let mut queue = Queue::new();
    queue.schedule(Tick(1), 0, payload(1)).unwrap();
    queue.schedule(Tick(3), 0, payload(3)).unwrap();
    let mut observed = Vec::new();
    assert_eq!(
        queue.run(Tick(9), 1, |queue, _, event| {
            assert_eq!(event.bytes, [event.id; 256]);
            observed.push(event.id);
            queue.schedule(Tick(2), 0, payload(2))
        }),
        Ok(StopReason::EventLimit)
    );
    assert_eq!(*dropped.borrow(), [1]);
    assert_eq!(
        queue.run(Tick(2), 10, |_, _, event| {
            assert_eq!(event.bytes, [event.id; 256]);
            observed.push(event.id);
            Ok(())
        }),
        Ok(StopReason::TickLimit)
    );
    assert_eq!(observed, [1, 2]);
    assert_eq!(*dropped.borrow(), [1, 2]);
    drop(queue);
    assert_eq!(*dropped.borrow(), [1, 2, 3]);
}
