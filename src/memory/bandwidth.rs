use serde::{Deserialize, Serialize};
use std::num::NonZeroU64;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Bandwidth {
    pub bytes_per_cycle: NonZeroU64,
    pub period: NonZeroU64,
}

impl Bandwidth {
    pub fn duration(self, bytes: u64) -> Result<u64, String> {
        bytes
            .div_ceil(self.bytes_per_cycle.get())
            .checked_mul(self.period.get())
            .ok_or_else(|| "bandwidth duration overflow".into())
    }
}

#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
pub(crate) struct TransferLayer {
    next_free: u64,
}

impl TransferLayer {
    pub(super) fn payload_end(&self, rate: Bandwidth) -> Option<u64> {
        self.next_free.checked_sub(rate.period.get())
    }

    pub fn reserve(
        &mut self,
        rate: Bandwidth,
        now: u64,
        bytes: u64,
        inherited: u64,
    ) -> Result<(u64, u64), String> {
        let earliest = now.max(self.next_free);
        let period = rate.period.get();
        let offset = (period - earliest % period) % period;
        let start = earliest
            .checked_add(offset)
            .ok_or("transfer edge overflow")?;
        let payload = inherited.max(rate.duration(bytes)?);
        self.next_free = start
            .checked_add(period)
            .and_then(|t| t.checked_add(payload))
            .ok_or("transfer release overflow")?;
        Ok((start, payload))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serialization_and_port_reservations() {
        let rate = Bandwidth {
            bytes_per_cycle: NonZeroU64::new(16).unwrap(),
            period: NonZeroU64::new(1).unwrap(),
        };
        assert_eq!(rate.duration(0).unwrap(), 0);
        assert_eq!(rate.duration(32).unwrap(), 2);
        assert_eq!(rate.duration(64).unwrap(), 4);
        let mut layer = TransferLayer::default();
        assert_eq!(layer.reserve(rate, 0, 0, 0).unwrap(), (0, 0));
        assert_eq!(layer.reserve(rate, 0, 32, 0).unwrap(), (1, 2));
        assert_eq!(layer.reserve(rate, 0, 64, 0).unwrap(), (4, 4));
        let mut other = TransferLayer::default();
        assert_eq!(other.reserve(rate, 0, 32, 4).unwrap(), (0, 4));
        assert_eq!(other.reserve(rate, 0, 0, 0).unwrap(), (5, 0));
    }

    #[test]
    fn alignment_and_overflow_are_checked() {
        let rate = Bandwidth {
            bytes_per_cycle: NonZeroU64::new(16).unwrap(),
            period: NonZeroU64::new(3).unwrap(),
        };
        assert_eq!(
            TransferLayer::default().reserve(rate, 1, 17, 0).unwrap(),
            (3, 6)
        );
        assert!(
            Bandwidth {
                bytes_per_cycle: NonZeroU64::new(1).unwrap(),
                ..rate
            }
            .duration(u64::MAX)
            .is_err()
        );
        assert!(
            TransferLayer::default()
                .reserve(rate, u64::MAX, 0, 0)
                .is_err()
        );
    }
}
