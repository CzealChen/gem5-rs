pub mod component;

pub type Counters = std::collections::BTreeMap<String, u64>;
pub type Layers = std::collections::BTreeMap<String, Counters>;

use crate::clock::Tick;
use serde::{Deserialize, Deserializer, Serialize, Serializer, de::Error};
use std::cmp::Ordering;
use std::collections::BinaryHeap;

/// Pending events ordered by tick, then ascending phase, then insertion order.
pub struct Queue<E> {
    now: Tick,
    phase: usize,
    next_sequence: u64,
    pending: BinaryHeap<Entry<E>>,
    front: Option<Entry<E>>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StopReason {
    Empty,
    TickLimit,
    EventLimit,
}

struct Entry<E> {
    key: (Tick, usize, u64),
    event: E,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct QueueState<E> {
    now: Tick,
    phase: usize,
    next_sequence: u64,
    pending: Vec<(Tick, usize, E)>,
}

impl<E: Serialize> Serialize for Queue<E> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut entries: Vec<_> = self.front.iter().chain(&self.pending).collect();
        entries.sort_unstable_by_key(|entry| entry.key.2);
        QueueState {
            now: self.now,
            phase: self.phase,
            next_sequence: self.next_sequence,
            pending: entries
                .into_iter()
                .map(|entry| (entry.key.0, entry.key.1, &entry.event))
                .collect(),
        }
        .serialize(serializer)
    }
}

impl<'de, E: Deserialize<'de>> Deserialize<'de> for Queue<E> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let state = QueueState::<E>::deserialize(deserializer)?;
        let dispatched = state
            .next_sequence
            .checked_sub(state.pending.len() as u64)
            .ok_or_else(|| D::Error::custom("more pending events than scheduled events"))?;
        if dispatched == 0 && (state.now != Tick(0) || state.phase != 0) {
            return Err(D::Error::custom(
                "queue advanced without dispatching an event",
            ));
        }
        let mut queue = Self {
            now: state.now,
            phase: state.phase,
            next_sequence: dispatched,
            ..Self::new()
        };
        for (tick, phase, event) in state.pending {
            queue
                .schedule_phase(tick, phase, event)
                .map_err(D::Error::custom)?;
        }
        Ok(queue)
    }
}

impl<E> Ord for Entry<E> {
    fn cmp(&self, other: &Self) -> Ordering {
        other.key.cmp(&self.key)
    }
}

impl<E> PartialOrd for Entry<E> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl<E> PartialEq for Entry<E> {
    fn eq(&self, other: &Self) -> bool {
        self.key == other.key
    }
}

impl<E> Eq for Entry<E> {}

impl<E> Default for Queue<E> {
    fn default() -> Self {
        Self::new()
    }
}

impl<E> Queue<E> {
    pub(crate) fn try_map<T>(
        &self,
        mut map: impl FnMut(Tick, &E) -> Result<T, String>,
    ) -> Result<Queue<T>, String> {
        let mut convert = |entry: &Entry<E>| -> Result<Entry<T>, String> {
            Ok(Entry {
                key: entry.key,
                event: map(entry.key.0, &entry.event)?,
            })
        };
        Ok(Queue {
            now: self.now,
            phase: self.phase,
            next_sequence: self.next_sequence,
            front: self.front.as_ref().map(&mut convert).transpose()?,
            pending: self.pending.iter().map(convert).collect::<Result<_, _>>()?,
        })
    }

    pub fn new() -> Self {
        Self {
            now: Tick(0),
            phase: 0,
            next_sequence: 0,
            pending: BinaryHeap::new(),
            front: None,
        }
    }

    pub fn now(&self) -> Tick {
        self.now
    }

    pub fn schedule(&mut self, at: Tick, phase: u8, event: E) -> Result<(), String> {
        self.schedule_phase(at, usize::from(phase), event)
    }

    pub(crate) fn schedule_phase(
        &mut self,
        at: Tick,
        phase: usize,
        event: E,
    ) -> Result<(), String> {
        if at < self.now {
            return Err(format!(
                "event tick {at} precedes current tick {}",
                self.now
            ));
        }
        if at == self.now && phase < self.phase {
            return Err(format!(
                "event phase {phase} precedes current phase {} at tick {at}",
                self.phase
            ));
        }
        let sequence = self.next_sequence;
        self.next_sequence = sequence.checked_add(1).ok_or("event sequence exhausted")?;
        let entry = Entry {
            key: (at, phase, sequence),
            event,
        };
        let entry = match self.front.as_mut() {
            Some(front) if entry.key < front.key => std::mem::replace(front, entry),
            Some(_) => entry,
            None if self.pending.peek().is_none_or(|next| entry.key < next.key) => {
                self.front = Some(entry);
                return Ok(());
            }
            None => entry,
        };
        self.pending.push(entry);
        Ok(())
    }

    pub fn schedule_after(&mut self, delay: Tick, phase: u8, event: E) -> Result<(), String> {
        let at = self
            .now
            .0
            .checked_add(delay.0)
            .ok_or_else(|| format!("event tick overflow: {} + {delay}", self.now))?;
        self.schedule(Tick(at), phase, event)
    }

    pub(crate) fn discard_while(&mut self, mut stale: impl FnMut(&E) -> bool) {
        while self
            .front
            .as_ref()
            .or_else(|| self.pending.peek())
            .is_some_and(|entry| stale(&entry.event))
        {
            self.front.take().or_else(|| self.pending.pop());
        }
    }

    pub fn pop(&mut self) -> Option<(Tick, E)> {
        let entry = self.front.take().or_else(|| self.pending.pop())?;
        self.now = entry.key.0;
        self.phase = entry.key.1;
        Some((self.now, entry.event))
    }

    pub fn is_empty(&self) -> bool {
        self.front.is_none() && self.pending.is_empty()
    }

    pub fn len(&self) -> usize {
        usize::from(self.front.is_some()) + self.pending.len()
    }

    pub(crate) fn next_tick(&self) -> Option<Tick> {
        self.front
            .as_ref()
            .or_else(|| self.pending.peek())
            .map(|entry| entry.key.0)
    }

    /// Dispatch up to `max_events` events through the inclusive tick `max_tick`.
    /// Each call starts a fresh event budget. The clock records the last popped
    /// tick, and pending events remain queued for the next call.
    pub fn run(
        &mut self,
        max_tick: Tick,
        max_events: u64,
        mut dispatch: impl FnMut(&mut Self, Tick, E) -> Result<(), String>,
    ) -> Result<StopReason, String> {
        let mut remaining = max_events;
        while let Some(next) = self.next_tick() {
            if next > max_tick {
                return Ok(StopReason::TickLimit);
            }
            if remaining == 0 {
                return Ok(StopReason::EventLimit);
            }
            let (tick, event) = self.pop().expect("a pending event was just observed");
            remaining -= 1;
            dispatch(self, tick, event)?;
        }
        Ok(StopReason::Empty)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finished_phases_cannot_be_reentered() {
        let mut queue = Queue::new();
        queue.schedule(Tick(3), 2, ()).unwrap();
        queue.pop().unwrap();
        assert!(queue.schedule(Tick(3), 1, ()).is_err());
        queue.schedule(Tick(3), 2, ()).unwrap();
        queue.schedule(Tick(4), 0, ()).unwrap();
    }

    #[test]
    fn queue_replays_ticks_phases_and_fifo_ties() {
        struct Event(&'static str);

        fn trace() -> Vec<(u64, &'static str)> {
            let mut queue = Queue::new();
            assert_eq!(queue.now(), Tick(0));
            queue.schedule(Tick(9), 0, Event("late")).unwrap();
            queue.schedule(Tick(3), 2, Event("first tie")).unwrap();
            queue.schedule(Tick(3), 2, Event("second tie")).unwrap();
            queue.schedule(Tick(3), 1, Event("early phase")).unwrap();
            assert!(!queue.is_empty());

            let mut trace = Vec::new();
            while let Some((tick, Event(name))) = queue.pop() {
                assert_eq!(queue.now(), tick);
                trace.push((tick.0, name));
            }
            assert!(queue.is_empty());
            assert_eq!(queue.now(), Tick(9));
            trace
        }

        let expected = [
            (3, "early phase"),
            (3, "first tie"),
            (3, "second tie"),
            (9, "late"),
        ];
        assert_eq!(trace(), expected);
        assert_eq!(trace(), expected);
    }

    #[test]
    fn scheduling_preserves_monotonic_time() {
        let mut queue = Queue::new();
        queue.schedule(Tick(7), 0, "advance").unwrap();
        assert_eq!(queue.pop(), Some((Tick(7), "advance")));
        assert!(queue.schedule(Tick(6), 0, "past").is_err());
        queue.schedule(Tick(7), 1, "same tick").unwrap();
        assert_eq!(queue.pop(), Some((Tick(7), "same tick")));
        assert!(queue.is_empty());
    }

    #[test]
    fn relative_scheduling_reaches_the_last_tick() {
        let mut queue = Queue::new();
        queue.schedule(Tick(u64::MAX - 2), 0, "advance").unwrap();
        assert_eq!(queue.pop(), Some((Tick(u64::MAX - 2), "advance")));
        assert!(queue.schedule_after(Tick(3), 0, "overflow").is_err());
        queue.schedule_after(Tick(2), 0, "last tick").unwrap();
        assert_eq!(queue.pop(), Some((Tick(u64::MAX), "last tick")));
        assert!(queue.is_empty());
    }

    #[test]
    fn run_applies_a_fresh_budget_to_each_batch() {
        let mut queue = Queue::new();
        queue.schedule(Tick(4), 0, 0).unwrap();
        let mut trace = Vec::new();
        let mut dispatch = |queue: &mut Queue<_>, tick: Tick, n| {
            trace.push((tick.0, n));
            queue.schedule_after(Tick(0), 0, n + 1)
        };

        assert_eq!(
            queue.run(Tick(4), 0, &mut dispatch),
            Ok(StopReason::EventLimit)
        );
        assert_eq!(queue.now(), Tick(0));
        assert_eq!(
            queue.run(Tick(4), 3, &mut dispatch),
            Ok(StopReason::EventLimit)
        );
        assert_eq!(queue.now(), Tick(4));
        assert_eq!(queue.run(Tick(4), 1, dispatch), Ok(StopReason::EventLimit));
        assert_eq!(trace, [(4, 0), (4, 1), (4, 2), (4, 3)]);
        assert_eq!(queue.pop(), Some((Tick(4), 4)));
    }

    #[test]
    fn run_dispatches_through_the_inclusive_tick_limit() {
        let mut queue = Queue::new();
        queue.schedule(Tick(8), 0, "late").unwrap();
        queue.schedule(Tick(3), 0, "timer").unwrap();
        let mut trace = Vec::new();
        let mut dispatch = |queue: &mut Queue<_>, tick: Tick, event| {
            trace.push((tick.0, event));
            if event == "timer" {
                queue.schedule_after(Tick(2), 0, "follow-up")?;
            }
            Ok(())
        };

        assert_eq!(
            queue.run(Tick(5), 10, &mut dispatch),
            Ok(StopReason::TickLimit)
        );
        assert_eq!(queue.now(), Tick(5));
        assert_eq!(queue.run(Tick(8), 1, dispatch), Ok(StopReason::Empty));
        assert_eq!(trace, [(3, "timer"), (5, "follow-up"), (8, "late")]);
        assert_eq!(queue.now(), Tick(8));
    }
}
