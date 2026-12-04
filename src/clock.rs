//! CPU edge alignment used by P2 timing models. The clock origin is tick zero.
use std::num::NonZeroU64;

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct Tick(pub u64);

impl std::fmt::Display for Tick {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(formatter)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CpuClock {
    period: NonZeroU64,
}

impl CpuClock {
    pub fn new(period: Tick) -> Option<Self> {
        NonZeroU64::new(period.0).map(|period| Self { period })
    }

    /// First CPU edge eligible to consume a response delivered at this tick.
    pub fn edge_at_or_after(self, tick: Tick) -> Option<Tick> {
        let offset = tick.0 % self.period;
        if offset == 0 {
            return Some(tick);
        }
        tick.0.checked_add(self.period.get() - offset).map(Tick)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn responses_at_edges_are_consumable_and_other_responses_round_up() {
        let clock = CpuClock::new(Tick(4)).unwrap();
        let expected = [0, 4, 4, 4, 4, 8, 8, 8, 8];
        for (tick, edge) in expected.into_iter().enumerate() {
            assert_eq!(clock.edge_at_or_after(Tick(tick as u64)), Some(Tick(edge)));
        }
    }

    #[test]
    fn periods_and_final_edges_are_checked_without_intermediate_overflow() {
        assert_eq!(CpuClock::new(Tick(0)), None);
        let clock = CpuClock::new(Tick(2)).unwrap();
        assert_eq!(clock.edge_at_or_after(Tick(u64::MAX)), None);
        let last = Tick(u64::MAX - 1);
        assert_eq!(clock.edge_at_or_after(last), Some(last));
        let slow = CpuClock::new(Tick(u64::MAX)).unwrap();
        assert_eq!(slow.edge_at_or_after(Tick(1)), Some(Tick(u64::MAX)));
    }
}
