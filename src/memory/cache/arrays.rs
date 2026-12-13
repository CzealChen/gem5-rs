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

    pub fn reserve(&mut self, now: u64, latency: u64) -> Result<u64, String> {
        let start = if self.available.is_empty() {
            now
        } else {
            let (port, available) = self
                .available
                .iter()
                .enumerate()
                .filter_map(|(p, t)| t.map(|t| (p, t)))
                .min_by_key(|&(p, t)| (t, p))
                .ok_or("array issue tick overflow")?;
            let start = now.max(available);
            self.available[port] = start.checked_add(self.interval);
            start
        };
        let end = start
            .checked_add(latency)
            .ok_or("array completion tick overflow")?;
        self.accesses = self
            .accesses
            .checked_add(1)
            .ok_or("array access counter overflow")?;
        self.wait_ticks = self
            .wait_ticks
            .checked_add(start - now)
            .ok_or("array wait counter overflow")?;
        Ok(end)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
