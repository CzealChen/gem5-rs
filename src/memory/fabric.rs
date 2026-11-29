//! Request arbitration for one bounded interconnect. Ingress lists reference
//! offers owned by the adjacent senders. Only grants reserve a forwarding slot.
use std::collections::{BTreeMap, VecDeque};
use std::ops::Range;

#[derive(Clone, Copy)]
pub(crate) struct Ingress {
    pub hop: usize,
    pub rank: usize,
}

#[derive(Clone)]
pub(crate) struct Link {
    pub range: Range<u64>,
    pub next: Option<Ingress>,
}

#[derive(Clone)]
pub(crate) struct Hop {
    pub capacity: usize,
    pub forward: u64,
    pub response: u64,
    pub inputs: usize,
    pub links: Vec<Link>,
}

#[derive(Clone, Default)]
pub(crate) struct Network {
    pub hops: Vec<Hop>,
    pub entries: BTreeMap<usize, Ingress>,
}

#[derive(Default)]
struct Sender {
    offers: VecDeque<usize>,
    rejected: bool,
}

pub(crate) struct Arbiter {
    senders: Vec<Sender>,
    next: usize,
    occupied: usize,
    capacity: usize,
    pub scheduled: bool,
}

impl Arbiter {
    pub fn new(inputs: usize, capacity: usize) -> Self {
        Self {
            senders: (0..inputs).map(|_| Sender::default()).collect(),
            next: 0,
            occupied: 0,
            capacity,
            scheduled: false,
        }
    }

    pub fn offer(&mut self, rank: usize, tx: usize) {
        self.senders[rank].offers.push_back(tx);
    }

    /// A rejected head stays at its sender until a release wakes that input.
    pub fn arbitrate(
        &mut self,
        wake: bool,
        mut attempt: impl FnMut(usize, bool, bool),
    ) -> Vec<usize> {
        self.scheduled = false;
        let mut grants = Vec::new();
        let count = self.senders.len();
        let mut rank = self.next;
        let mut idle = 0;
        while idle < count {
            let sender = &mut self.senders[rank];
            if let Some(&tx) = sender.offers.front()
                && (!sender.rejected || wake)
            {
                let accepted = self.occupied < self.capacity;
                attempt(tx, sender.rejected, accepted);
                if accepted {
                    sender.offers.pop_front();
                    sender.rejected = false;
                    self.occupied += 1;
                    grants.push(tx);
                    self.next = (rank + 1) % count;
                    idle = 0;
                } else {
                    sender.rejected = true;
                    idle += 1;
                }
            } else {
                idle += 1;
            }
            rank = (rank + 1) % count;
        }
        grants
    }

    pub fn release(&mut self) -> bool {
        self.occupied -= 1;
        self.senders.iter().any(|s| !s.offers.is_empty())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retry_loser_keeps_the_same_offer_until_granted() {
        let mut bus = Arbiter::new(3, 1);
        for i in 0..3 {
            bus.offer(i, i);
        }
        let mut attempts = Vec::new();
        assert_eq!(
            bus.arbitrate(false, |i, r, a| attempts.push((i, r, a))),
            [0]
        );
        assert!(bus.release());
        assert_eq!(bus.arbitrate(true, |i, r, a| attempts.push((i, r, a))), [1]);
        assert!(bus.release());
        assert_eq!(bus.arbitrate(true, |i, r, a| attempts.push((i, r, a))), [2]);
        assert!(!bus.release());
        assert!(attempts.contains(&(2, true, false)));
        assert!(attempts.contains(&(2, true, true)));
    }
}
