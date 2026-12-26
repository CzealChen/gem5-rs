use std::collections::VecDeque;

pub(super) struct TimeBuffer<T> {
    entries: VecDeque<(u64, T)>,
}

impl<T> Default for TimeBuffer<T> {
    fn default() -> Self {
        Self {
            entries: VecDeque::new(),
        }
    }
}

impl<T> TimeBuffer<T> {
    pub(super) fn send(&mut self, due: u64, item: T) {
        if self.entries.back().is_none_or(|(last, _)| *last <= due) {
            self.entries.push_back((due, item));
        } else {
            let index = self.entries.partition_point(|(tick, _)| *tick <= due);
            self.entries.insert(index, (due, item));
        }
    }

    pub(super) fn ready(&self, at: u64) -> bool {
        self.entries.front().is_some_and(|(tick, _)| *tick <= at)
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.entries.len()
    }

    pub(super) fn last_at(&mut self, due: u64) -> Option<&mut T> {
        self.entries
            .back_mut()
            .filter(|(last, _)| *last == due)
            .map(|(_, item)| item)
    }

    pub(super) fn pop_ready(&mut self, at: u64) -> Option<T> {
        if !self.ready(at) {
            return None;
        }
        self.entries.pop_front().map(|(_, item)| item)
    }

    pub(super) fn retain(&mut self, mut keep: impl FnMut(&T) -> bool) {
        self.entries.retain(|(_, item)| keep(item));
    }

    pub(super) fn iter(&self) -> impl Iterator<Item = &T> {
        self.entries.iter().map(|(_, item)| item)
    }

    pub(super) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub(super) fn clear(&mut self) {
        self.entries.clear();
    }
}

#[derive(Default)]
pub(super) struct Backpressure {
    changes: TimeBuffer<bool>,
    sent: bool,
    visible: bool,
}

impl Backpressure {
    pub(super) fn report(&mut self, due: u64, blocked: bool) {
        if blocked != self.sent {
            self.changes.send(due, blocked);
            self.sent = blocked;
        }
    }

    pub(super) fn blocked(&mut self, at: u64) -> bool {
        while let Some(blocked) = self.changes.pop_ready(at) {
            self.visible = blocked;
        }
        self.visible
    }

    pub(super) fn idle_at(&self, next_edge: u64) -> bool {
        !self.sent
            && self
                .changes
                .entries
                .back()
                .is_none_or(|(due, _)| *due <= next_edge)
    }
}

pub(crate) struct SkidBuffer<T> {
    entries: VecDeque<T>,
    capacity: usize,
}

impl<T> SkidBuffer<T> {
    pub(crate) fn new(capacity: usize) -> Self {
        debug_assert!(capacity > 0);
        Self {
            entries: VecDeque::new(),
            capacity,
        }
    }

    pub(crate) fn push_back(&mut self, item: T) -> Result<(), T> {
        if self.entries.len() >= self.capacity {
            return Err(item);
        }
        self.entries.push_back(item);
        Ok(())
    }

    pub(crate) fn front(&self) -> Option<&T> {
        self.entries.front()
    }

    pub(crate) fn pop_front(&mut self) -> Option<T> {
        self.entries.pop_front()
    }

    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    pub(crate) fn clear(&mut self) {
        self.entries.clear();
    }
}

pub(crate) struct StageQueue<T> {
    delay: u64,
    capacity: usize,
    skid: SkidBuffer<T>,
    delayed: TimeBuffer<T>,
}

impl<T> StageQueue<T> {
    pub(crate) fn new(delay: u64, capacity: usize) -> Self {
        debug_assert!(capacity > 0);
        Self {
            delay,
            capacity,
            skid: SkidBuffer::new(capacity),
            delayed: TimeBuffer::default(),
        }
    }

    pub(crate) fn push(&mut self, at: u64, item: T) -> bool {
        if self.len() >= self.capacity {
            return false;
        }
        self.delayed.send(at.saturating_add(self.delay), item);
        true
    }

    pub(crate) fn advance(&mut self, at: u64) {
        while let Some(item) = self.delayed.pop_ready(at) {
            if self.skid.push_back(item).is_err() {
                panic!("stage queue skid capacity");
            }
        }
    }

    pub(crate) fn has_backlog(&self) -> bool {
        self.skid.front().is_some()
    }

    pub(crate) fn front_ready(&mut self, at: u64) -> bool {
        self.advance(at);
        self.has_backlog()
    }

    pub(crate) fn front(&mut self, at: u64) -> Option<&T> {
        self.advance(at);
        self.skid.front()
    }

    pub(crate) fn pop_ready(&mut self, at: u64) -> Option<T> {
        self.advance(at);
        self.skid.pop_front()
    }

    pub(crate) fn len(&self) -> usize {
        self.delayed.entries.len() + self.skid.len()
    }

    pub(crate) fn has_space(&self) -> bool {
        self.len() < self.capacity
    }

    pub(crate) fn count_where(&self, predicate: impl Fn(&T) -> bool) -> usize {
        self.skid
            .entries
            .iter()
            .filter(|item| predicate(item))
            .count()
            + self.delayed.iter().filter(|item| predicate(item)).count()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.len() == 0
    }

    #[cfg(test)]
    pub(crate) fn items(&self) -> impl Iterator<Item = &T> {
        self.skid.entries.iter().chain(self.delayed.iter())
    }

    pub(crate) fn clear(&mut self) {
        self.delayed.clear();
        self.skid.clear();
    }

    pub(crate) fn drain(&mut self) -> Vec<T> {
        self.drain_range(0..self.len())
    }

    pub(crate) fn drain_range(&mut self, range: std::ops::Range<usize>) -> Vec<T> {
        let split = self.skid.len();
        let ready = range.start.min(split)..range.end.min(split);
        let delayed = range.start.saturating_sub(split)..range.end.saturating_sub(split);
        self.skid
            .entries
            .drain(ready)
            .chain(self.delayed.entries.drain(delayed).map(|(_, item)| item))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn variable_latency_messages_arrive_in_due_order_with_stable_ties() {
        let mut messages = TimeBuffer::default();
        messages.send(8, 1);
        messages.send(4, 2);
        messages.send(4, 3);
        assert_eq!(messages.pop_ready(4), Some(2));
        assert_eq!(messages.pop_ready(4), Some(3));
        assert_eq!(messages.pop_ready(7), None);
        assert_eq!(messages.pop_ready(8), Some(1));
    }

    #[test]
    fn timed_messages_preserve_same_edge_order_and_cancel_in_flight() {
        let mut messages = TimeBuffer::default();
        messages.send(6, 1);
        messages.send(6, 2);
        messages.send(9, 3);
        messages.retain(|seq| *seq < 3);
        assert_eq!(messages.pop_ready(5), None);
        assert_eq!(messages.pop_ready(6), Some(1));
        assert_eq!(messages.pop_ready(8), Some(2));
        assert!(messages.is_empty());
    }

    #[test]
    fn delay_keeps_entries_unavailable_until_ready_tick() {
        let mut queue = StageQueue::new(2, 4);
        assert!(queue.push(10, "load"));
        assert_eq!(queue.pop_ready(11), None);
        assert_eq!(queue.pop_ready(12), Some("load"));
        assert!(queue.is_empty());
    }

    #[test]
    fn full_queue_backpressures_until_consumer_removes_entry() {
        let mut queue = StageQueue::new(1, 1);
        assert!(queue.push(0, 7));
        assert!(!queue.push(0, 8));
        assert_eq!(queue.pop_ready(1), Some(7));
        assert!(queue.push(2, 9));
        assert_eq!(queue.pop_ready(3), Some(9));
    }

    #[test]
    fn skid_buffer_preserves_order_and_enforces_capacity() {
        let mut skid = SkidBuffer::new(2);
        skid.push_back(1).unwrap();
        skid.push_back(2).unwrap();
        assert_eq!(skid.push_back(3), Err(3));
        assert_eq!(skid.front(), Some(&1));
        assert_eq!(skid.pop_front(), Some(1));
        assert_eq!(skid.pop_front(), Some(2));
        assert_eq!(skid.pop_front(), None);
        skid.clear();
        assert_eq!(skid.len(), 0);
    }

    #[test]
    fn drain_returns_matured_entries_before_delayed_entries() {
        let mut queue = StageQueue::new(2, 4);
        assert!(queue.push(0, 1));
        queue.advance(2);
        assert!(queue.push(2, 2));
        assert_eq!(queue.drain(), vec![1, 2]);
        assert!(queue.is_empty());
    }
}
