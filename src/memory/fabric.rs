//! Request arbitration for one bounded interconnect. Ingress lists reference
//! offers owned by the adjacent senders. Only grants reserve a forwarding slot.
use crate::clock::Tick;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::ops::Range;

#[derive(Clone, Copy)]
pub(crate) struct Ingress {
    pub hop: usize,
    pub rank: usize,
}

#[derive(Clone, Copy)]
pub(crate) enum Receiver {
    Router(Ingress),
    DirectRouter,
    Cache(usize),
    Target(u64),
}

#[derive(Clone)]
pub(crate) struct Link {
    pub range: Range<u64>,
    pub receiver: Receiver,
}

pub(crate) struct ReturnPath {
    pub hop: usize,
    pub entered_at: u64,
    pub input_rank: usize,
}

mod layer;
pub(crate) use layer::TransferLayers;

#[derive(Clone)]
pub(crate) struct Hop {
    pub name: String,
    pub depth: usize,
    pub capacity: usize,
    pub bandwidth: Option<super::bandwidth::Bandwidth>,
    pub forward: u64,
    pub response: u64,
    pub offer_limits: Vec<usize>,
    pub links: Vec<Link>,
}

#[derive(Clone, Default)]
pub(crate) struct Network {
    pub direct: Option<String>,
    pub direct_targets: BTreeSet<u64>,
    pub functional_path: Option<Vec<usize>>,
    pub observation_paths: BTreeMap<usize, Vec<usize>>,
    pub hops: Vec<Hop>,
    pub entries: BTreeMap<usize, Receiver>,
}

impl Network {
    pub fn ordered_caches(
        &self,
        caches: impl Iterator<Item = usize>,
    ) -> Result<Vec<usize>, String> {
        let mut parents: BTreeMap<usize, BTreeSet<usize>> =
            caches.map(|id| (id, BTreeSet::new())).collect();
        let ids: Vec<_> = parents.keys().copied().collect();
        for id in ids {
            let mut pending = vec![*self.entries.get(&id).ok_or("cache output is unbound")?];
            let mut visited = BTreeSet::new();
            while let Some(receiver) = pending.pop() {
                match receiver {
                    Receiver::Cache(next) => {
                        parents
                            .get_mut(&next)
                            .ok_or("cache receiver is unbound")?
                            .insert(id);
                    }
                    Receiver::Router(input) if visited.insert(input.hop) => {
                        pending.extend(self.hops[input.hop].links.iter().map(|link| link.receiver));
                    }
                    _ => (),
                }
            }
        }
        let mut order = Vec::new();
        while !parents.is_empty() {
            let next = parents
                .iter()
                .find(|(_, predecessors)| predecessors.is_empty())
                .map(|(&id, _)| id)
                .ok_or("cyclic cache hierarchy")?;
            parents.remove(&next);
            for predecessors in parents.values_mut() {
                predecessors.remove(&next);
            }
            order.push(next);
        }
        Ok(order)
    }

    pub fn enters_direct_router(&self, port: usize) -> bool {
        matches!(self.entries.get(&port), Some(Receiver::DirectRouter))
    }
}

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct InterconnectStats {
    pub capacity_wait_ticks: u64,
    pub request_wait_ticks: u64,
    pub response_wait_ticks: u64,
    pub forward_ticks: u64,
    pub round_trip_ticks: u64,
    pub accepted: u64,
    pub rejected: u64,
    pub retries: u64,
    pub forwarded: u64,
    pub responses: u64,
    pub request_bytes: u64,
    pub response_bytes: u64,
    pub peak_occupied: usize,
}

impl InterconnectStats {
    pub(super) fn record_response(&mut self, elapsed: u64, bytes: u64) -> Result<(), String> {
        let responses = self
            .responses
            .checked_add(1)
            .ok_or("interconnect response counter overflow")?;
        let round_trip_ticks = self
            .round_trip_ticks
            .checked_add(elapsed)
            .ok_or("interconnect round trip counter overflow")?;
        let response_bytes = self
            .response_bytes
            .checked_add(bytes)
            .ok_or("interconnect response byte counter overflow")?;
        self.responses = responses;
        self.round_trip_ticks = round_trip_ticks;
        self.response_bytes = response_bytes;
        Ok(())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Head {
    Ready,
    Waiting,
    Scheduled { retry: bool },
    Retry,
}

pub(crate) struct Sender<T = Tick> {
    offers: VecDeque<(usize, T)>,
    limit: usize,
    state: Head,
}

impl<T: Copy> Sender<T> {
    pub fn new(limit: usize) -> Self {
        Self {
            offers: VecDeque::new(),
            limit,
            state: Head::Ready,
        }
    }

    pub fn offer(&mut self, tx: usize, context: T) -> Result<bool, String> {
        if self.offers.len() >= self.limit {
            return Err("sender offer limit exceeded".into());
        }
        self.offers.push_back((tx, context));
        Ok(self.offers.len() == 1)
    }

    pub fn is_empty(&self) -> bool {
        self.offers.is_empty()
    }

    pub fn head(&self) -> Option<(usize, T)> {
        self.offers.front().copied()
    }

    pub fn candidate(&self) -> Option<(usize, T, bool)> {
        let retry = match self.state {
            Head::Ready => false,
            Head::Retry => true,
            _ => return None,
        };
        self.head().map(|(tx, context)| (tx, context, retry))
    }

    pub fn decide(&mut self, accepted: bool) {
        if accepted {
            self.offers.pop_front().expect("offered request");
            self.state = Head::Ready;
        } else {
            self.state = Head::Waiting;
        }
    }

    pub fn withdraw(&mut self, tx: usize) -> bool {
        if self.offers.front().is_some_and(|&(id, _)| id == tx) {
            self.offers.pop_front();
            self.state = Head::Ready;
            !self.offers.is_empty()
        } else {
            self.offers.retain(|&(id, _)| id != tx);
            false
        }
    }

    pub fn schedule(&mut self) -> Option<usize> {
        let &(tx, _) = self.offers.front()?;
        let retry = match self.state {
            Head::Ready => false,
            Head::Waiting => true,
            _ => return None,
        };
        self.state = Head::Scheduled { retry };
        Some(tx)
    }

    pub fn resume(&mut self, tx: usize) -> bool {
        if let Head::Scheduled { retry } = self.state
            && self.offers.front().is_some_and(|&(head, _)| head == tx)
        {
            self.state = if retry { Head::Retry } else { Head::Ready };
            return true;
        }
        false
    }
}

pub(crate) struct Decision {
    pub tx: usize,
    pub rank: usize,
    pub offered_at: Tick,
    pub retry: bool,
    pub accepted: bool,
}

pub(crate) struct Arbiter {
    senders: Vec<Sender>,
    next: usize,
    occupied: usize,
    capacity: usize,
    pub scheduled: bool,
    pub stats: InterconnectStats,
}

impl Arbiter {
    pub fn save(&self) -> Result<(usize, InterconnectStats), String> {
        if self.scheduled || self.occupied != 0 || self.senders.iter().any(|s| !s.is_empty()) {
            return Err("interconnect is not drained".into());
        }
        Ok((self.next, self.stats))
    }

    pub fn restore(&mut self, (next, stats): (usize, InterconnectStats)) -> Result<(), String> {
        if next >= self.senders.len() || (stats.accepted == 0 && next != 0) {
            return Err("invalid arbiter cursor".into());
        }
        if stats.responses != stats.accepted
            || stats.forwarded > stats.accepted
            || stats.retries > stats.rejected
            || stats.peak_occupied > self.capacity
            || stats.peak_occupied as u64 > stats.accepted
            || (stats.peak_occupied == 0 && stats.accepted != 0)
        {
            return Err("invalid drained interconnect statistics".into());
        }
        self.next = next;
        self.stats = stats;
        Ok(())
    }

    pub fn new(offer_limits: &[usize], capacity: usize) -> Self {
        Self {
            senders: offer_limits
                .iter()
                .map(|&limit| Sender::new(limit))
                .collect(),
            next: 0,
            occupied: 0,
            capacity,
            scheduled: false,
            stats: InterconnectStats::default(),
        }
    }

    pub fn withdraw(&mut self, rank: usize, tx: usize) -> bool {
        self.senders[rank].withdraw(tx)
    }

    pub fn offer(&mut self, rank: usize, tx: usize, at: Tick) -> Result<bool, String> {
        self.senders[rank].offer(tx, at)
    }

    pub fn resume(&mut self, rank: usize, tx: usize) -> bool {
        self.senders[rank].resume(tx)
    }

    pub fn arbitrate(&mut self, suspended: &BTreeSet<usize>) -> Vec<Decision> {
        self.scheduled = false;
        let mut decisions = Vec::new();
        let count = self.senders.len();
        let mut rank = self.next;
        let mut idle = 0;
        while idle < count {
            let sender = &mut self.senders[rank];
            if let Some((tx, offered_at, retry)) = sender.candidate()
                && !suspended.contains(&tx)
            {
                let accepted = self.occupied < self.capacity;
                self.stats.retries += u64::from(retry);
                self.stats.rejected += u64::from(!accepted);
                decisions.push(Decision {
                    tx,
                    rank,
                    offered_at,
                    retry,
                    accepted,
                });
                sender.decide(accepted);
                if accepted {
                    self.occupied += 1;
                    self.stats.peak_occupied = self.stats.peak_occupied.max(self.occupied);
                    self.next = (rank + 1) % count;
                    idle = 0;
                } else {
                    idle += 1;
                }
            } else {
                idle += 1;
            }
            rank = (rank + 1) % count;
        }
        decisions
    }

    pub fn release(&mut self) -> Vec<(usize, usize)> {
        self.occupied -= 1;
        self.senders
            .iter_mut()
            .enumerate()
            .filter_map(|(rank, sender)| {
                if sender.state != Head::Waiting {
                    return None;
                }
                sender.schedule().map(|tx| (rank, tx))
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grants(
        bus: &mut Arbiter,
        mut attempt: impl FnMut(usize, bool, bool),
    ) -> Vec<(usize, usize, Tick)> {
        bus.arbitrate(&BTreeSet::new())
            .into_iter()
            .filter_map(|d| {
                attempt(d.tx, d.retry, d.accepted);
                d.accepted.then_some((d.tx, d.rank, d.offered_at))
            })
            .collect()
    }

    #[test]
    fn withdrawn_retry_cannot_wake_a_replacement_on_the_same_input() {
        let mut bus = Arbiter::new(&[2], 1);
        bus.offer(0, 1, Tick(0)).unwrap();
        bus.offer(0, 2, Tick(0)).unwrap();
        assert_eq!(grants(&mut bus, |_, _, _| {}), [(1, 0, Tick(0))]);
        assert_eq!(bus.release(), [(0, 2)]);
        assert!(!bus.withdraw(0, 2));
        bus.offer(0, 3, Tick(1)).unwrap();
        bus.offer(0, 4, Tick(1)).unwrap();
        assert_eq!(grants(&mut bus, |_, _, _| {}), [(3, 0, Tick(1))]);
        assert_eq!(bus.release(), [(0, 4)]);
        assert!(!bus.resume(0, 2));
        assert!(grants(&mut bus, |_, _, _| panic!()).is_empty());
        assert!(bus.resume(0, 4));
        assert!(!bus.resume(0, 4));
        assert_eq!(grants(&mut bus, |_, _, _| {}), [(4, 0, Tick(1))]);
        assert_eq!(bus.stats.retries, 1);
    }

    #[test]
    fn withdrawing_a_rejected_head_preserves_the_next_offers_arrival() {
        let mut bus = Arbiter::new(&[3], 1);
        bus.offer(0, 1, Tick(0)).unwrap();
        bus.offer(0, 2, Tick(0)).unwrap();
        assert_eq!(grants(&mut bus, |_, _, _| {}), [(1, 0, Tick(0))]);
        bus.offer(0, 3, Tick(4)).unwrap();
        assert!(bus.withdraw(0, 2));
        assert!(bus.release().is_empty());
        assert_eq!(
            grants(&mut bus, |tx, retry, accepted| assert_eq!(
                (tx, retry, accepted),
                (3, false, true)
            )),
            [(3, 0, Tick(4))]
        );
        assert!(bus.release().is_empty());
        assert_eq!(bus.stats.retries, 0);
        bus.save().unwrap();
    }

    #[test]
    fn retry_loser_keeps_the_same_offer_until_granted() {
        let mut bus = Arbiter::new(&[1; 3], 1);
        for i in 0..3 {
            bus.offer(i, i, Tick(7)).unwrap();
        }
        let mut attempts = Vec::new();
        assert_eq!(
            grants(&mut bus, |i, r, a| attempts.push((i, r, a))),
            [(0, 0, Tick(7))]
        );
        for (rank, tx) in bus.release() {
            assert!(bus.resume(rank, tx));
        }
        assert_eq!(
            grants(&mut bus, |i, r, a| attempts.push((i, r, a))),
            [(1, 1, Tick(7))]
        );
        for (rank, tx) in bus.release() {
            assert!(bus.resume(rank, tx));
        }
        assert_eq!(
            grants(&mut bus, |i, r, a| attempts.push((i, r, a))),
            [(2, 2, Tick(7))]
        );
        assert!(bus.release().is_empty());
        assert!(attempts.contains(&(2, true, false)));
        assert!(attempts.contains(&(2, true, true)));
    }
}
