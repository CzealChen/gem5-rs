use crate::memory::{bandwidth::Bandwidth, cache};
use serde::{Deserialize, Serialize};
use std::{num::NonZeroU64, sync::LazyLock};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PerformanceProfile {
    pub pipeline: crate::cpu::PipelineConfig,
    pub ticks_per_second: NonZeroU64,
    pub cpu_period: NonZeroU64,
    pub ram_latency: NonZeroU64,
    pub ram_capacity: u64,
    pub ram_issue_interval: u64,
    pub ram_bandwidth: Bandwidth,
    pub interconnect_capacity: usize,
    pub bus_bandwidth: Bandwidth,
    pub memory_bus_bandwidth: Bandwidth,
    pub l1: cache::Config,
    pub l2: cache::Config,
}

pub(crate) static MEMORY: LazyLock<PerformanceProfile> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../../configs/performance.json"))
        .expect("valid built-in performance memory profile")
});
