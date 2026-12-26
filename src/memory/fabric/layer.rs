use super::{Hop, InterconnectStats};
use crate::clock::Tick;
use crate::memory::bandwidth::{Bandwidth, TransferLayer};
use std::collections::BTreeMap;

#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
pub(crate) struct TransferLayers {
    requests: BTreeMap<usize, TransferLayer>,
    responses: BTreeMap<usize, TransferLayer>,
}

impl TransferLayers {
    pub(crate) fn reserve_request(
        &mut self,
        output: usize,
        rate: Bandwidth,
        now: u64,
        bytes: u64,
        inherited: u64,
    ) -> Result<(u64, u64), String> {
        let mut layer = self.requests.get(&output).cloned().unwrap_or_default();
        let reservation = layer.reserve(rate, now, bytes, inherited)?;
        self.requests.insert(output, layer);
        Ok(reservation)
    }

    pub(crate) fn reserve_response(
        &mut self,
        rank: usize,
        rate: Bandwidth,
        now: u64,
        bytes: u64,
        inherited: u64,
        schedule: impl FnOnce(u64) -> Result<(), String>,
    ) -> Result<(u64, u64), String> {
        let mut layer = self.responses.get(&rank).cloned().unwrap_or_default();
        let reservation = layer.reserve(rate, now, bytes, inherited)?;
        schedule(reservation.0)?;
        self.responses.insert(rank, layer);
        Ok(reservation)
    }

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outputs_and_return_ports_serialize_independently_and_commit_after_scheduling() {
        let rate = Bandwidth {
            bytes_per_cycle: 16u64.try_into().unwrap(),
            period: 2u64.try_into().unwrap(),
        };
        let mut layers = TransferLayers::default();
        assert_eq!(layers.reserve_request(0, rate, 1, 32, 0).unwrap(), (2, 4));
        assert_eq!(layers.reserve_request(1, rate, 1, 16, 0).unwrap(), (2, 2));
        assert_eq!(layers.reserve_request(0, rate, 1, 0, 0).unwrap(), (8, 0));
        assert_eq!(
            layers
                .reserve_response(0, rate, 1, 0, 6, |_| Ok(()))
                .unwrap(),
            (2, 6)
        );
        assert_eq!(
            layers
                .reserve_response(1, rate, 1, 0, 0, |_| Ok(()))
                .unwrap(),
            (2, 0)
        );
        let result = layers.reserve_response(0, rate, 1, 32, 0, |start| {
            assert_eq!(start, 10);
            Err("queue full".into())
        });
        assert_eq!(result.unwrap_err(), "queue full");
        assert_eq!(
            layers
                .reserve_response(0, rate, 1, 32, 0, |_| Ok(()))
                .unwrap(),
            (10, 4)
        );
    }

    #[test]
    fn failed_request_reservation_keeps_drained_checkpoint_valid() {
        let rate = Bandwidth {
            bytes_per_cycle: 16u64.try_into().unwrap(),
            period: 2u64.try_into().unwrap(),
        };
        let hop = Hop {
            name: "bus".into(),
            depth: 0,
            capacity: 1,
            bandwidth: Some(rate),
            forward: 0,
            response: 0,
            offer_limits: vec![1],
            links: vec![],
        };
        let mut layers = TransferLayers::default();
        assert!(layers.reserve_request(0, rate, u64::MAX, 8, 0).is_err());
        layers
            .validate(&hop, &(0, InterconnectStats::default()), Tick(0))
            .unwrap();
    }
}
