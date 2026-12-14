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

#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
pub(crate) struct TransferLayers {
    pub requests: BTreeMap<usize, super::bandwidth::TransferLayer>,
    pub responses: BTreeMap<usize, super::bandwidth::TransferLayer>,
}

impl TransferLayers {
    pub fn validate(
        &self,
        hop: &Hop,
        (next, stats): &(usize, InterconnectStats),
        tick: Tick,
    ) -> Result<(), String> {
        let invalid = || format!("invalid transfer layers for {}", hop.name);
        let Some(rate) = hop.bandwidth.filter(|_| stats.accepted > 0) else {
            return (self.requests.is_empty() && self.responses.is_empty())
                .then_some(())
                .ok_or_else(invalid);
        };
        if self.requests.is_empty()
            || self.responses.is_empty()
            || self.requests.len() as u64 > stats.accepted
            || self.responses.len() as u64 > stats.accepted
        {
            return Err(invalid());
        }
        for (&output, layer) in &self.requests {
            if output > hop.links.len()
                || (output == hop.links.len() && stats.forwarded == stats.accepted)
                || layer
                    .payload_end(rate)
                    .is_none_or(|end| stats.request_bytes == 0 && end > tick.0)
            {
                return Err(invalid());
            }
        }
        for (&rank, layer) in &self.responses {
            if rank >= hop.offer_limits.len()
                || layer.payload_end(rate).is_none_or(|end| end > tick.0)
            {
                return Err(invalid());
            }
        }
        if !self
            .responses
            .keys()
            .any(|rank| (rank + 1) % hop.offer_limits.len() == *next)
        {
            return Err(invalid());
        }
        Ok(())
    }
}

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

#[derive(Default)]
struct Sender {
    offers: VecDeque<(usize, Tick)>,
    limit: usize,
    rejected: bool,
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
        if self.scheduled
            || self.occupied != 0
            || self
                .senders
                .iter()
                .any(|s| s.rejected || !s.offers.is_empty())
        {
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
                .map(|&limit| Sender {
                    limit,
                    ..Sender::default()
                })
                .collect(),
            next: 0,
            occupied: 0,
            capacity,
            scheduled: false,
            stats: InterconnectStats::default(),
        }
    }

    pub fn withdraw(&mut self, tx: usize) {
        for sender in &mut self.senders {
            if sender.offers.front().is_some_and(|(id, _)| *id == tx) {
                sender.rejected = false;
            }
            sender.offers.retain(|(pending, _)| *pending != tx);
        }
    }

    pub fn offer(&mut self, rank: usize, tx: usize, at: Tick) -> Result<(), String> {
        let sender = &mut self.senders[rank];
        if sender.offers.len() >= sender.limit {
            return Err(format!("input {rank} exceeded its sender offer limit"));
        }
        sender.offers.push_back((tx, at));
        Ok(())
    }

    /// A rejected head stays at its sender until a release wakes that input.
    pub fn arbitrate(
        &mut self,
        wake: bool,
        mut attempt: impl FnMut(usize, bool, bool),
    ) -> Vec<(usize, usize, Tick)> {
        self.scheduled = false;
        let mut grants = Vec::new();
        let count = self.senders.len();
        let mut rank = self.next;
        let mut idle = 0;
        while idle < count {
            let sender = &mut self.senders[rank];
            if let Some(&(tx, offered_at)) = sender.offers.front()
                && (!sender.rejected || wake)
            {
                let accepted = self.occupied < self.capacity;
                self.stats.retries += u64::from(sender.rejected);
                self.stats.rejected += u64::from(!accepted);
                attempt(tx, sender.rejected, accepted);
                if accepted {
                    sender.offers.pop_front();
                    sender.rejected = false;
                    self.occupied += 1;
                    self.stats.peak_occupied = self.stats.peak_occupied.max(self.occupied);
                    grants.push((tx, rank, offered_at));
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
    fn withdrawing_a_rejected_head_preserves_the_next_offers_arrival() {
        let mut bus = Arbiter::new(&[3], 1);
        bus.offer(0, 1, Tick(0)).unwrap();
        bus.offer(0, 2, Tick(0)).unwrap();
        assert_eq!(bus.arbitrate(false, |_, _, _| {}), [(1, 0, Tick(0))]);
        bus.offer(0, 3, Tick(4)).unwrap();
        bus.withdraw(2);
        assert!(bus.release());
        assert_eq!(
            bus.arbitrate(true, |tx, retry, accepted| assert_eq!(
                (tx, retry, accepted),
                (3, false, true)
            )),
            [(3, 0, Tick(4))]
        );
        assert!(!bus.release());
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
            bus.arbitrate(false, |i, r, a| attempts.push((i, r, a))),
            [(0, 0, Tick(7))]
        );
        assert!(bus.release());
        assert_eq!(
            bus.arbitrate(true, |i, r, a| attempts.push((i, r, a))),
            [(1, 1, Tick(7))]
        );
        assert!(bus.release());
        assert_eq!(
            bus.arbitrate(true, |i, r, a| attempts.push((i, r, a))),
            [(2, 2, Tick(7))]
        );
        assert!(!bus.release());
        assert!(attempts.contains(&(2, true, false)));
        assert!(attempts.contains(&(2, true, true)));
    }
}
