use std::collections::VecDeque;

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
    delayed: VecDeque<(u64, T)>,
}

impl<T> StageQueue<T> {
    pub(crate) fn new(delay: u64, capacity: usize) -> Self {
        debug_assert!(capacity > 0);
        Self {
            delay,
            capacity,
            skid: SkidBuffer::new(capacity),
            delayed: VecDeque::new(),
        }
    }

    pub(crate) fn push(&mut self, at: u64, item: T) -> bool {
        if self.len() >= self.capacity {
            return false;
        }
        self.delayed
            .push_back((at.saturating_add(self.delay), item));
        true
    }

    pub(crate) fn advance(&mut self, at: u64) {
        while self.delayed.front().is_some_and(|(ready, _)| *ready <= at) {
            let (_, item) = self.delayed.pop_front().expect("ready stage entry");
            if self.skid.push_back(item).is_err() {
                panic!("stage queue skid capacity");
            }
        }
    }

    pub(crate) fn front_ready(&mut self, at: u64) -> bool {
        self.advance(at);
        self.skid.front().is_some()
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
        self.delayed.len() + self.skid.len()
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
            + self
                .delayed
                .iter()
                .filter(|(_, item)| predicate(item))
                .count()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.len() == 0
    }

    #[cfg(test)]
    pub(crate) fn items(&self) -> impl Iterator<Item = &T> {
        self.skid
            .entries
            .iter()
            .chain(self.delayed.iter().map(|(_, item)| item))
    }

    pub(crate) fn clear(&mut self) {
        self.delayed.clear();
        self.skid.clear();
    }

    pub(crate) fn drain(&mut self) -> Vec<T> {
        let mut items = Vec::with_capacity(self.len());
        while let Some(item) = self.skid.pop_front() {
            items.push(item);
        }
        while let Some((_, item)) = self.delayed.pop_front() {
            items.push(item);
        }
        items
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
