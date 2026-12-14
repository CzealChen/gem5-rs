use serde::{Deserialize, Serialize};
use std::num::{NonZeroU64, NonZeroUsize};

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ArrayPorts {
    pub ports: NonZeroUsize,
    pub issue_interval: NonZeroU64,
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Array {
    available: Vec<Option<u64>>,
    interval: u64,
    pub accesses: u64,
    pub wait_ticks: u64,
}

impl Array {
    pub(crate) fn restore(&mut self, saved: Self) -> Result<(), String> {
        if self.available.len() != saved.available.len() || self.interval != saved.interval {
            return Err("cache array ports differ from checkpoint".into());
        }
        *self = saved;
        Ok(())
    }

    pub fn new(config: Option<ArrayPorts>) -> Result<Self, String> {
        let mut available = Vec::new();
        if let Some(config) = config {
            available
                .try_reserve_exact(config.ports.get())
                .map_err(|e| e.to_string())?;
            available.resize(config.ports.get(), Some(0));
        }
        Ok(Self {
            available,
            interval: config.map_or(0, |c| c.issue_interval.get()),
            accesses: 0,
            wait_ticks: 0,
        })
    }

    pub fn reserve_scan(&mut self, now: u64, latency: u64, count: usize) -> Result<u64, String> {
        let ports = self.available.len().max(1);
        let rounds = (count / ports) as u64;
        let mut first = u64::MAX;
        let mut last = now;
        let mut initial_wait = 0u128;
        for available in &self.available {
            let Some(at) = available else {
                return (0..count).try_fold(now, |_, _| self.reserve(now, latency));
            };
            let start = now.max(*at);
            first = first.min(start);
            last = last.max(start);
            initial_wait += u128::from(start - now);
        }
        if rounds > 0
            && (self.available.is_empty() || last - first < self.interval)
            && let Some(span) = (rounds - 1).checked_mul(self.interval)
            && let Some(end) = last.checked_add(span).and_then(|t| t.checked_add(latency))
        {
            let batched = count - count % ports;
            let wait = initial_wait * u128::from(rounds) + u128::from(span) * batched as u128 / 2;
            if let Ok(wait_ticks) = u64::try_from(u128::from(self.wait_ticks) + wait)
                && let Some(accesses) = self.accesses.checked_add(batched as u64)
            {
                for at in &mut self.available {
                    *at = (now.max(at.unwrap()) + span).checked_add(self.interval);
                }
                self.accesses = accesses;
                self.wait_ticks = wait_ticks;
                return (batched..count).try_fold(end, |_, _| self.reserve(now, latency));
            }
        }
        (0..count).try_fold(now, |_, _| self.reserve(now, latency))
    }

    pub fn reserve(&mut self, now: u64, latency: u64) -> Result<u64, String> {
        let (start, port) = if self.available.is_empty() {
            (now, None)
        } else {
            let (port, available) = self
                .available
                .iter()
                .enumerate()
                .filter_map(|(p, t)| t.map(|t| (p, t)))
                .min_by_key(|&(p, t)| (t, p))
                .ok_or("array issue tick overflow")?;
            (now.max(available), Some(port))
        };
        let end = start
            .checked_add(latency)
            .ok_or("array completion tick overflow")?;
        let accesses = self
            .accesses
            .checked_add(1)
            .ok_or("array access counter overflow")?;
        let wait_ticks = self
            .wait_ticks
            .checked_add(start - now)
            .ok_or("array wait counter overflow")?;
        if let Some(port) = port {
            self.available[port] = start.checked_add(self.interval);
        }
        self.accesses = accesses;
        self.wait_ticks = wait_ticks;
        Ok(end)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check_scan(array: &mut Array, now: u64, latency: u64, count: usize) {
        let mut scalar = array.clone();
        let expected = (0..count).try_fold(now, |_, _| scalar.reserve(now, latency));
        assert_eq!(array.reserve_scan(now, latency, count), expected);
        assert_eq!(array.available, scalar.available);
        assert_eq!(array.accesses, scalar.accesses);
        assert_eq!(array.wait_ticks, scalar.wait_ticks);
    }

    #[test]
    fn multiport_scans_preserve_each_port_after_partial_rounds_and_overflow() {
        for ports in 2..=7 {
            for busy in 0..=ports {
                let mut initial = Array::new(Some(ArrayPorts {
                    ports: NonZeroUsize::new(ports).unwrap(),
                    issue_interval: NonZeroU64::new(5).unwrap(),
                }))
                .unwrap();
                for _ in 0..busy {
                    initial.reserve(7, 0).unwrap();
                }
                for now in [6, 7, 8, 12, 20, u64::MAX - 6] {
                    for count in 0..=ports * 4 {
                        check_scan(&mut initial.clone(), now, 1, count);
                    }
                }
            }
        }
    }

    #[test]
    fn scan_matches_individual_reservations_including_busy_ports_and_overflow() {
        for ports in 0..=3 {
            let mut array = Array::new(NonZeroUsize::new(ports).map(|ports| ArrayPorts {
                ports,
                issue_interval: NonZeroU64::new(3).unwrap(),
            }))
            .unwrap();
            array.reserve(5, 1).unwrap();
            for (now, latency, count) in [
                (5, 2, 1),
                (6, 0, 8),
                (100, 5, 13),
                (u64::MAX - 4, 1, 2),
                (u64::MAX, 1, 3),
            ] {
                check_scan(&mut array, now, latency, count);
            }
        }
    }

    #[test]
    fn scan_charges_wait_without_overflowing_the_intermediate_sum() {
        let mut array = Array::new(Some(ArrayPorts {
            ports: NonZeroUsize::MIN,
            issue_interval: NonZeroU64::MIN,
        }))
        .unwrap();
        let start = u64::MAX / 2;
        array.reserve(start - 1, 0).unwrap();
        assert_eq!(array.reserve_scan(0, 0, 2).unwrap(), start + 1);
        assert_eq!(array.wait_ticks, u64::MAX);
        assert_eq!(
            array.reserve_scan(0, 0, 2).unwrap_err(),
            "array wait counter overflow"
        );
        assert_eq!(array.accesses, 3);
        assert_eq!(array.available, [Some(start + 2)]);
        assert_eq!(array.reserve(start + 2, 0).unwrap(), start + 2);
    }

    #[test]
    fn failed_reservation_preserves_port_and_access_count() {
        let mut array = Array::new(Some(ArrayPorts {
            ports: NonZeroUsize::MIN,
            issue_interval: NonZeroU64::MIN,
        }))
        .unwrap();
        assert_eq!(
            array.reserve(u64::MAX, 1).unwrap_err(),
            "array completion tick overflow"
        );
        assert_eq!(array.available, [Some(0)]);
        assert_eq!(array.accesses, 0);
        array.accesses = u64::MAX;
        assert_eq!(
            array.reserve(u64::MAX, 0).unwrap_err(),
            "array access counter overflow"
        );
        assert_eq!(array.available, [Some(0)]);
        assert_eq!(array.accesses, u64::MAX);
    }

    #[test]
    fn ports_limit_initiation_without_serializing_access_latency() {
        let config = ArrayPorts {
            ports: NonZeroUsize::new(2).unwrap(),
            issue_interval: NonZeroU64::new(3).unwrap(),
        };
        let mut ports = Array::new(Some(config)).unwrap();
        assert_eq!(ports.reserve(0, 10).unwrap(), 10);
        assert_eq!(ports.reserve(0, 10).unwrap(), 10);
        assert_eq!(ports.reserve(0, 10).unwrap(), 13);
        assert_eq!(ports.reserve(0, 10).unwrap(), 13);
        assert_eq!(ports.reserve(8, 10).unwrap(), 18);
        assert_eq!(ports.wait_ticks, 6);
        let mut unlimited = Array::new(None).unwrap();
        assert_eq!(unlimited.reserve(0, 10).unwrap(), 10);
        assert_eq!(unlimited.reserve(0, 10).unwrap(), 10);
        assert!(unlimited.reserve(u64::MAX, 1).is_err());
    }
}
