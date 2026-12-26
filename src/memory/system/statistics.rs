use super::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Default, Serialize, Deserialize)]
struct Hop {
    first_attempts: u64,
    retries: u64,
    rejected: u64,
    accepted: u64,
    responses: u64,
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub(super) struct Port {
    pub(super) submitted: u64,
    pub(super) withdrawn: u64,
    pub(super) invalidated: u64,
    completed: u64,
    delivered: u64,
    late_responses: u64,
    #[serde(default)]
    pub(super) response_rejected: u64,
    #[serde(default)]
    pub(super) response_retries: u64,
    admission_ticks: u64,
    service_ticks: u64,
    delivery_ticks: u64,
    #[serde(flatten)]
    first: Hop,
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub(super) struct Traffic {
    pub(super) port: Port,
    downstream: Vec<Hop>,
}

impl Traffic {
    pub(super) fn response(&mut self, depth: usize) {
        if depth > 0 {
            self.downstream[depth - 1].responses += 1;
        }
    }

    pub(super) fn validate(&self) -> Result<(), String> {
        let p = &self.port;
        if p.first.accepted.checked_add(p.withdrawn) != Some(p.submitted)
            || p.first.accepted != p.completed
            || p.completed != p.delivered
            || p.invalidated != p.late_responses
            || p.invalidated > p.delivered
            || p.response_rejected != p.response_retries
            || std::iter::once(&p.first)
                .chain(&self.downstream)
                .any(|hop| {
                    hop.responses != hop.accepted
                        || hop.retries > hop.rejected
                        || hop.first_attempts.checked_add(hop.retries)
                            != hop.accepted.checked_add(hop.rejected)
                })
        {
            return Err("unbalanced drained port statistics".into());
        }
        Ok(())
    }
}

impl System<'_> {
    pub(crate) fn name_port(&mut self, port: SourceId, name: &str) {
        self.ports.name(port, name);
    }

    pub(super) fn record_submission(&mut self, tx: usize) {
        let tracked = self.transactions.get_mut(&tx).unwrap();
        tracked.submitted_at = self.queue.now().0;
        self.traffic
            .get_mut(&tracked.record.request.source)
            .unwrap()
            .port
            .submitted += 1;
    }

    pub(super) fn record_admission(&mut self, tx: usize, outcome: TargetSend, retry: bool) {
        let at = self.queue.now();
        let rejected = outcome == TargetSend::Rejected;
        self.stats.rejected += u64::from(rejected);
        self.stats.retries += u64::from(retry);
        let tracked = self.transactions.get_mut(&tx).unwrap();
        let record = &mut tracked.record;
        if self.trace {
            record.record_attempt(at.0, retry);
        }
        let traffic = self.traffic.get_mut(&record.request.source).unwrap();
        let depth = self.transfers.get(&tx).map_or(0, |t| t.path.len());
        for probe in &mut self.admission_probes {
            probe(Admission {
                at,
                request: &record.request,
                depth,
                retry,
                outcome,
            });
        }
        let hop = if depth == 0 {
            &mut traffic.port.first
        } else {
            if traffic.downstream.len() < depth {
                traffic.downstream.resize_with(depth, Hop::default);
            }
            &mut traffic.downstream[depth - 1]
        };
        hop.first_attempts += u64::from(!retry);
        hop.retries += u64::from(retry);
        hop.rejected += u64::from(rejected);
        hop.accepted += u64::from(!rejected);
        if record.accepted_at.is_some() {
            return;
        }
        if !rejected {
            traffic.port.admission_ticks += at.0 - tracked.submitted_at;
            record.accepted_at = Some(at.0);
            if record.parent_id.is_none() {
                self.stats.accept(&record.request.operation);
                self.in_flight += 1;
            }
        }
        if record.parent_id.is_none()
            && let Some(owner) = record.request.initiator
        {
            self.sources
                .get_mut(&owner)
                .expect("registered source")
                .as_source_mut()
                .on_admission(at, &record.request, outcome);
        }
    }

    pub(super) fn record_completion(&mut self, tx: usize) {
        let record = &mut self.transactions.get_mut(&tx).unwrap().record;
        let now = self.queue.now().0;
        record.completed_at = Some(now);
        let port = &mut self.traffic.get_mut(&record.request.source).unwrap().port;
        port.completed += 1;
        port.service_ticks += now - record.accepted_at.expect("admitted transaction");
    }

    pub(super) fn record_delivery(&mut self, tx: usize) {
        let tracked = self.transactions.get_mut(&tx).unwrap();
        let record = &mut tracked.record;
        let now = self.queue.now().0;
        record.delivered_at = Some(now);
        let port = &mut self.traffic.get_mut(&record.request.source).unwrap().port;
        port.delivered += 1;
        port.first.responses += 1;
        port.late_responses += u64::from(tracked.invalidated);
        port.delivery_ticks += now - record.completed_at.expect("completed transaction");
    }

    pub(super) fn snapshot_ports(&self, layers: &mut Layers) {
        for (id, traffic) in &self.traffic {
            let label = self.ports.label(*id);
            let port = &traffic.port;
            let mut counts = counters(port);
            for (name, value) in [
                (
                    "pending",
                    port.submitted - port.first.accepted - port.withdrawn,
                ),
                ("inflight", port.first.accepted - port.delivered),
                ("returning", port.completed - port.delivered),
            ] {
                counts.insert(format!("{name}_begin"), 0);
                counts.insert(format!("{name}_end"), value);
            }
            layers.insert(format!("port/{label}"), counts);
            for (index, hop) in traffic.downstream.iter().enumerate() {
                layers.insert(format!("hop/{label}/{}", index + 1), counters(hop));
            }
        }
    }
}
