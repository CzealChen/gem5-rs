//! CPU edge alignment used by P2 timing models. The clock origin is tick zero.
use std::num::NonZeroU64;

#[derive(
    Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, serde::Serialize, serde::Deserialize,
)]
#[serde(transparent)]
pub struct Tick(pub u64);

impl std::fmt::Display for Tick {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(formatter)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct CpuClock {
    period: NonZeroU64,
}

impl CpuClock {
    pub fn new(period: Tick) -> Option<Self> {
        NonZeroU64::new(period.0).map(|period| Self { period })
    }

    pub fn period(self) -> Tick {
        Tick(self.period.get())
    }

    pub fn after_cycles(self, at: Tick, cycles: u64) -> Option<Tick> {
        self.period
            .get()
            .checked_mul(cycles)?
            .checked_add(at.0)
            .map(Tick)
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

const PICOSECONDS_PER_SECOND: u128 = 1_000_000_000_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PicosecondTickError {
    ZeroTicksPerSecond,
    Inexact {
        picoseconds: u64,
        ticks_per_second: u64,
    },
    Overflow,
}

pub(crate) fn ticks_from_picoseconds(
    picoseconds: u64,
    ticks_per_second: u64,
) -> Result<Tick, PicosecondTickError> {
    if ticks_per_second == 0 {
        return Err(PicosecondTickError::ZeroTicksPerSecond);
    }
    let numerator = u128::from(picoseconds) * u128::from(ticks_per_second);
    if !numerator.is_multiple_of(PICOSECONDS_PER_SECOND) {
        return Err(PicosecondTickError::Inexact {
            picoseconds,
            ticks_per_second,
        });
    }
    u64::try_from(numerator / PICOSECONDS_PER_SECOND)
        .map(Tick)
        .map_err(|_| PicosecondTickError::Overflow)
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
        assert_eq!(
            clock.after_cycles(Tick(1), u64::MAX / 2),
            Some(Tick(u64::MAX))
        );
        assert_eq!(clock.after_cycles(Tick(2), u64::MAX / 2), None);
        assert_eq!(clock.after_cycles(Tick(0), u64::MAX), None);
        let slow = CpuClock::new(Tick(u64::MAX)).unwrap();
        assert_eq!(slow.edge_at_or_after(Tick(1)), Some(Tick(u64::MAX)));
    }

    #[test]
    fn picosecond_conversion_is_exact_and_reports_zero_frequency_and_overflow() {
        assert_eq!(
            ticks_from_picoseconds(833, 1_000_000_000_000),
            Ok(Tick(833))
        );
        assert_eq!(
            ticks_from_picoseconds(14_160, 1_000_000_000_000),
            Ok(Tick(14_160))
        );
        assert_eq!(ticks_from_picoseconds(0, 1_000_000_000_000), Ok(Tick(0)));
        assert_eq!(
            ticks_from_picoseconds(833, 2_000_000_000_000),
            Ok(Tick(1_666))
        );
        assert_eq!(
            ticks_from_picoseconds(833, 0),
            Err(PicosecondTickError::ZeroTicksPerSecond)
        );
        assert_eq!(
            ticks_from_picoseconds(833, 1_000_000_000),
            Err(PicosecondTickError::Inexact {
                picoseconds: 833,
                ticks_per_second: 1_000_000_000,
            })
        );
        assert_eq!(
            ticks_from_picoseconds(u64::MAX, 2_000_000_000_000),
            Err(PicosecondTickError::Overflow)
        );
    }
}
