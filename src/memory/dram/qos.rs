use super::config::{QosPolicyConfig, QosPolicyState, QosPriority, RequestorId};
use std::cmp::Ordering;
use std::collections::BTreeMap;

pub(crate) trait QosPolicy: Send {
    fn schedule(
        &mut self,
        requestor: RequestorId,
        bytes: u64,
        request_priority: QosPriority,
    ) -> QosPriority;
    fn state(&self) -> QosPolicyState;
}

struct RequestPriorityPolicy;

impl QosPolicy for RequestPriorityPolicy {
    fn schedule(&mut self, _: RequestorId, _: u64, request_priority: QosPriority) -> QosPriority {
        request_priority
    }

    fn state(&self) -> QosPolicyState {
        QosPolicyState::RequestPriority
    }
}

struct FixedPriorityPolicy {
    default_priority: QosPriority,
    priority_map: BTreeMap<RequestorId, QosPriority>,
}

impl QosPolicy for FixedPriorityPolicy {
    fn schedule(&mut self, requestor: RequestorId, _: u64, _: QosPriority) -> QosPriority {
        self.priority_map
            .get(&requestor)
            .copied()
            .unwrap_or(self.default_priority)
    }

    fn state(&self) -> QosPolicyState {
        QosPolicyState::FixedPriority {
            default_priority: self.default_priority,
            requestor_priorities: self
                .priority_map
                .iter()
                .map(|(requestor, priority)| (*requestor, *priority))
                .collect(),
        }
    }
}

struct ProportionalFairPolicy {
    weight: f64,
    max_priority: QosPriority,
    history: Vec<(RequestorId, f64)>,
}

impl QosPolicy for ProportionalFairPolicy {
    fn schedule(&mut self, requestor: RequestorId, bytes: u64, _: QosPriority) -> QosPriority {
        self.history
            .sort_by(|left, right| right.1.partial_cmp(&left.1).unwrap_or(Ordering::Equal));
        let served_bytes = bytes as f64;
        let mut priority = QosPriority(0);
        for (index, (id, score)) in self.history.iter_mut().enumerate() {
            if *id == requestor {
                priority = QosPriority(
                    u8::try_from(index)
                        .unwrap_or(u8::MAX)
                        .min(self.max_priority.0),
                );
                *score = ((1.0 - self.weight) * *score) + (self.weight * served_bytes);
            } else {
                *score *= 1.0 - self.weight;
            }
        }
        priority
    }

    fn state(&self) -> QosPolicyState {
        QosPolicyState::ProportionalFair {
            weight: self.weight,
            requestor_scores: self.history.clone(),
        }
    }
}

fn max_priority(qos_priorities: usize) -> QosPriority {
    QosPriority(u8::try_from(qos_priorities.saturating_sub(1)).unwrap_or(u8::MAX))
}

pub(crate) fn build_policy(config: &QosPolicyConfig, qos_priorities: usize) -> Box<dyn QosPolicy> {
    match config {
        QosPolicyConfig::RequestPriority => Box::new(RequestPriorityPolicy),
        QosPolicyConfig::FixedPriority {
            default_priority,
            requestor_priorities,
        } => Box::new(fixed_policy(
            *default_priority,
            requestor_priorities.iter().copied(),
        )),
        QosPolicyConfig::ProportionalFair {
            weight,
            requestor_scores,
        } => Box::new(fair_policy(
            *weight,
            requestor_scores.clone(),
            qos_priorities,
        )),
    }
}

pub(crate) fn restore_policy(state: &QosPolicyState, qos_priorities: usize) -> Box<dyn QosPolicy> {
    match state {
        QosPolicyState::RequestPriority => Box::new(RequestPriorityPolicy),
        QosPolicyState::FixedPriority {
            default_priority,
            requestor_priorities,
        } => Box::new(fixed_policy(
            *default_priority,
            requestor_priorities.iter().copied(),
        )),
        QosPolicyState::ProportionalFair {
            weight,
            requestor_scores,
        } => Box::new(fair_policy(
            *weight,
            requestor_scores.clone(),
            qos_priorities,
        )),
    }
}

fn fixed_policy(
    default_priority: QosPriority,
    requestor_priorities: impl Iterator<Item = (RequestorId, QosPriority)>,
) -> FixedPriorityPolicy {
    let mut priority_map = BTreeMap::new();
    for (requestor, priority) in requestor_priorities {
        priority_map.entry(requestor).or_insert(priority);
    }
    FixedPriorityPolicy {
        default_priority,
        priority_map,
    }
}

fn fair_policy(
    weight: f64,
    history: Vec<(RequestorId, f64)>,
    qos_priorities: usize,
) -> ProportionalFairPolicy {
    ProportionalFairPolicy {
        weight,
        max_priority: max_priority(qos_priorities),
        history,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixed_priority_policy_maps_requestors_with_a_default() {
        let config = QosPolicyConfig::FixedPriority {
            default_priority: QosPriority(1),
            requestor_priorities: vec![
                (RequestorId(2), QosPriority(3)),
                (RequestorId(4), QosPriority(2)),
            ],
        };
        let mut policy = build_policy(&config, 4);
        assert_eq!(
            policy.schedule(RequestorId(2), 64, QosPriority(0)),
            QosPriority(3)
        );
        assert_eq!(
            policy.schedule(RequestorId(4), 64, QosPriority(0)),
            QosPriority(2)
        );
        assert_eq!(
            policy.schedule(RequestorId(9), 64, QosPriority(0)),
            QosPriority(1)
        );
        assert_eq!(
            policy.state(),
            QosPolicyState::FixedPriority {
                default_priority: QosPriority(1),
                requestor_priorities: vec![
                    (RequestorId(2), QosPriority(3)),
                    (RequestorId(4), QosPriority(2))
                ],
            }
        );
    }

    #[test]
    fn proportional_fair_policy_updates_scores_and_restores_state() {
        let config = QosPolicyConfig::ProportionalFair {
            weight: 0.5,
            requestor_scores: vec![(RequestorId(0), 0.0), (RequestorId(1), 100.0)],
        };
        let mut policy = build_policy(&config, 2);
        assert_eq!(
            policy.schedule(RequestorId(0), 64, QosPriority(0)),
            QosPriority(1)
        );
        assert_eq!(
            policy.schedule(RequestorId(1), 64, QosPriority(0)),
            QosPriority(0)
        );
        assert_eq!(
            policy.schedule(RequestorId(0), 64, QosPriority(0)),
            QosPriority(1)
        );
        let state = policy.state();
        assert_eq!(
            state,
            QosPolicyState::ProportionalFair {
                weight: 0.5,
                requestor_scores: vec![(RequestorId(1), 28.5), (RequestorId(0), 40.0)],
            }
        );
        let mut restored = restore_policy(&state, 2);
        assert_eq!(
            restored.schedule(RequestorId(1), 0, QosPriority(0)),
            QosPriority(1)
        );
    }
}
