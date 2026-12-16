use super::config::QosPolicyConfig;
use std::cmp::Ordering;
use std::collections::BTreeMap;

pub(crate) trait QosPolicy: Send {
    fn schedule(&mut self, requestor: u64, bytes: u64, request_priority: u8) -> u8;
    fn state(&self) -> QosPolicyConfig;
}

struct RequestPriorityPolicy;

impl QosPolicy for RequestPriorityPolicy {
    fn schedule(&mut self, _: u64, _: u64, request_priority: u8) -> u8 {
        request_priority
    }

    fn state(&self) -> QosPolicyConfig {
        QosPolicyConfig::RequestPriority
    }
}

struct FixedPriorityPolicy {
    default_priority: u8,
    priority_map: BTreeMap<u64, u8>,
    requestor_priorities: Vec<(u64, u8)>,
}

impl QosPolicy for FixedPriorityPolicy {
    fn schedule(&mut self, requestor: u64, _: u64, _: u8) -> u8 {
        self.priority_map
            .get(&requestor)
            .copied()
            .unwrap_or(self.default_priority)
    }

    fn state(&self) -> QosPolicyConfig {
        QosPolicyConfig::FixedPriority {
            default_priority: self.default_priority,
            requestor_priorities: self.requestor_priorities.clone(),
        }
    }
}

struct ProportionalFairPolicy {
    weight: f64,
    max_priority: u8,
    history: Vec<(u64, f64)>,
}

impl QosPolicy for ProportionalFairPolicy {
    fn schedule(&mut self, requestor: u64, bytes: u64, _: u8) -> u8 {
        self.history
            .sort_by(|left, right| right.1.partial_cmp(&left.1).unwrap_or(Ordering::Equal));
        let served_bytes = bytes as f64;
        let mut priority = 0u8;
        for (index, (id, score)) in self.history.iter_mut().enumerate() {
            if *id == requestor {
                priority = u8::try_from(index)
                    .unwrap_or(u8::MAX)
                    .min(self.max_priority);
                *score = ((1.0 - self.weight) * *score) + (self.weight * served_bytes);
            } else {
                *score *= 1.0 - self.weight;
            }
        }
        priority
    }

    fn state(&self) -> QosPolicyConfig {
        QosPolicyConfig::ProportionalFair {
            weight: self.weight,
            requestor_scores: self.history.clone(),
        }
    }
}

pub(crate) fn build_policy(config: &QosPolicyConfig, qos_priorities: usize) -> Box<dyn QosPolicy> {
    match config {
        QosPolicyConfig::RequestPriority => Box::new(RequestPriorityPolicy),
        QosPolicyConfig::FixedPriority {
            default_priority,
            requestor_priorities,
        } => {
            let mut priority_map = BTreeMap::new();
            for (requestor, priority) in requestor_priorities {
                priority_map.entry(*requestor).or_insert(*priority);
            }
            Box::new(FixedPriorityPolicy {
                default_priority: *default_priority,
                priority_map,
                requestor_priorities: requestor_priorities.clone(),
            })
        }
        QosPolicyConfig::ProportionalFair {
            weight,
            requestor_scores,
        } => Box::new(ProportionalFairPolicy {
            weight: *weight,
            max_priority: u8::try_from(qos_priorities.saturating_sub(1)).unwrap_or(u8::MAX),
            history: requestor_scores.clone(),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_priority_policy_preserves_the_request_priority() {
        let mut policy = build_policy(&QosPolicyConfig::RequestPriority, 4);
        assert_eq!(policy.schedule(7, 64, 3), 3);
        assert_eq!(policy.state(), QosPolicyConfig::RequestPriority);
    }

    #[test]
    fn fixed_priority_policy_maps_requestors_with_a_default() {
        let config = QosPolicyConfig::FixedPriority {
            default_priority: 1,
            requestor_priorities: vec![(2, 3), (4, 2)],
        };
        let mut policy = build_policy(&config, 4);
        assert_eq!(policy.schedule(2, 64, 0), 3);
        assert_eq!(policy.schedule(4, 64, 0), 2);
        assert_eq!(policy.schedule(9, 64, 0), 1);
        assert_eq!(policy.state(), config);
    }

    #[test]
    fn proportional_fair_policy_updates_scores_and_restores_state() {
        let config = QosPolicyConfig::ProportionalFair {
            weight: 0.5,
            requestor_scores: vec![(0, 0.0), (1, 100.0)],
        };
        let mut policy = build_policy(&config, 2);
        assert_eq!(policy.schedule(0, 64, 0), 1);
        assert_eq!(policy.schedule(1, 64, 0), 0);
        assert_eq!(policy.schedule(0, 64, 0), 1);
        let state = policy.state();
        assert_eq!(
            state,
            QosPolicyConfig::ProportionalFair {
                weight: 0.5,
                requestor_scores: vec![(1, 28.5), (0, 40.0)],
            }
        );
        let mut restored = build_policy(&state, 2);
        assert_eq!(restored.schedule(1, 0, 0), 1);
    }
}
