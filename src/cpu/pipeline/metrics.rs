use crate::memory::Counters;
use std::collections::VecDeque;

const OCCUPANCY: [&str; 6] = ["0", "1", "2", "3", "4", "5_plus"];
const COMMIT_SLOTS: [&str; 7] = [
    "retired",
    "terminal",
    "store_full",
    "data_wait",
    "synchronizing",
    "frontend",
    "pipeline",
];

const STAGES: [&str; 5] = ["if", "id", "ex", "mem", "wb"];
const BUCKETS: [&str; 9] = [
    "1", "2", "3", "4", "5_8", "9_16", "17_32", "33_64", "65_plus",
];
const ORIGINS: [&str; 4] = ["mem_alu", "mem_load", "wb_alu", "wb_load"];
const ROLES: [&str; 8] = [
    "alu_rs1",
    "alu_rs2",
    "load_address",
    "store_address",
    "store_data",
    "branch_rs1",
    "branch_rs2",
    "jalr_target",
];

#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
pub(super) enum CommitSlot {
    Retired,
    Terminal,
    StoreFull,
    DataWait,
    Synchronizing,
    Frontend,
    Pipeline,
}

pub(super) struct EdgeCount(u64);

pub(super) enum Counter {
    ExecutionSerialized,
    StorePendingForwarded,
    LoadDependencyWait,
    LoadReadyBlocked,
    ConditionalBranches,
    ConditionalRedirects,
    Jal,
    Jalr,
    WrongPathFetches,
    FetchIntervalWait,
    FetchTargetWait,
    StoreFull,
    StorePartialWait,
    StoreLookupStarted,
    StoreLookupWait,
    StoreOrderWait,
    RecoveryStarted,
    RecoveryCompleted,
}

enum Histogram {
    LoadCompletion,
    StoreCompletion,
    CommitGap,
    Recovery,
}

#[derive(Default, Clone, serde::Serialize, serde::Deserialize)]
pub(super) struct Metrics {
    scalars: Scalars,
    stages: [[u64; 6]; 5],
    bypasses: [[u64; 8]; 4],
    histograms: [[u64; 9]; 4],
    occupancy: [u64; 6],
    frontend: [[u64; 6]; 3],
    commit_slots: [u64; 7],
    pub advanced: [bool; 5],
    pub flushed: [bool; 5],
    last_commit: Option<u64>,
    recoveries: VecDeque<(u64, u64)>,
}

#[derive(Default, Clone, serde::Serialize, serde::Deserialize)]
struct Scalars {
    wrong_path_fetches: u64,
    fetch_request_full_cycles: u64,
    fetch_buffer_full_cycles: u64,
    fetch_stale_cycles: u64,
    fetch_empty_cycles: u64,
    fetch_interval_wait_cycles: u64,
    fetch_target_wait_cycles: u64,
    execution_serialized_cycles: u64,
    store_pending_forwarded: u64,
    store_full_cycles: u64,
    store_partial_wait_cycles: u64,
    store_lookup_started: u64,
    store_lookup_wait_cycles: u64,
    store_order_wait_cycles: u64,
    store_completion_ticks: u64,
    load_completion_ticks: u64,
    load_completion_cycles: u64,
    load_completed: u64,
    store_completion_cycles: u64,
    store_retired: u64,
    store_forwarded: u64,
    store_completed: u64,
    predictions: u64,
    btb_hits: u64,
    ras_predictions: u64,
    ras_errors: u64,
    direction_errors: u64,
    target_errors: u64,
    edges: u64,
    load_dependency_wait: u64,
    load_ready_blocked: u64,
    conditional_branches: u64,
    conditional_redirects: u64,
    jal: u64,
    jalr: u64,
    recovery_started: u64,
    recovery_completed: u64,
    recovery_cycles: u64,
    commit_gap_cycles: u64,
}

impl Metrics {
    pub fn load_completed(&mut self, ticks: u64, period: u64) {
        self.scalars.load_completed += 1;
        self.scalars.load_completion_ticks += ticks;
        self.histogram(Histogram::LoadCompletion, ticks.div_ceil(period).max(1));
    }
    pub fn store_retired(&mut self) {
        self.scalars.store_retired += 1;
    }
    pub fn store_completed(&mut self, ticks: u64, period: u64) {
        self.scalars.store_completed += 1;
        self.scalars.store_completion_ticks += ticks;
        self.histogram(Histogram::StoreCompletion, ticks.div_ceil(period).max(1));
    }
    pub fn store_forwarded(&mut self) {
        self.scalars.store_forwarded += 1;
    }

    pub fn prediction(&mut self, prediction: super::Prediction, taken: bool, target: u64) {
        self.scalars.predictions += 1;
        self.scalars.ras_predictions += u64::from(prediction.ras);
        self.scalars.ras_errors += u64::from(prediction.ras && prediction.next != target);
        self.scalars.btb_hits += u64::from(prediction.hit);
        self.scalars.direction_errors += u64::from(prediction.taken != taken);
        self.scalars.target_errors +=
            u64::from(prediction.taken && taken && prediction.next != target);
    }

    pub fn counters(&self) -> Counters {
        let mut counters: Counters = crate::memory::counters(&self.scalars)
            .into_iter()
            .map(|(k, v)| (format!("pipeline.{k}"), v))
            .collect();
        for (stage, counts) in STAGES.iter().zip(self.stages) {
            for (field, value) in ["valid", "idle", "advanced", "blocked", "waiting", "flushed"]
                .iter()
                .zip(counts)
            {
                counters.insert(format!("pipeline.stage.{stage}.{field}"), value);
            }
        }
        for (origin, counts) in ORIGINS.iter().zip(self.bypasses) {
            for (role, value) in ROLES.iter().zip(counts) {
                counters.insert(format!("pipeline.bypass.{origin}.{role}"), value);
            }
        }
        for (name, counts) in [
            "commit_gap",
            "recovery",
            "store_completion",
            "load_completion",
        ]
        .iter()
        .zip(self.histograms)
        {
            for (bucket, value) in BUCKETS.iter().zip(counts) {
                counters.insert(format!("pipeline.{name}.{bucket}"), value);
            }
        }
        for (bucket, count) in ["0", "1", "2", "3", "4", "5_plus"]
            .iter()
            .zip(self.occupancy)
        {
            counters.insert(format!("pipeline.store_occupancy.{bucket}"), count);
        }
        for (name, buckets) in ["fetch_requests", "fetch_slots", "fetch_stale"]
            .iter()
            .zip(self.frontend)
        {
            for (bucket, value) in OCCUPANCY.iter().zip(buckets) {
                counters.insert(format!("pipeline.{name}.{bucket}"), value);
            }
        }
        for (name, value) in COMMIT_SLOTS.iter().zip(self.commit_slots) {
            counters.insert(format!("pipeline.commit_slots.{name}"), value);
        }
        counters
    }

    pub fn add(&mut self, key: Counter, value: u64) {
        let field = match key {
            Counter::WrongPathFetches => &mut self.scalars.wrong_path_fetches,
            Counter::FetchIntervalWait => &mut self.scalars.fetch_interval_wait_cycles,
            Counter::FetchTargetWait => &mut self.scalars.fetch_target_wait_cycles,
            Counter::StorePartialWait => &mut self.scalars.store_partial_wait_cycles,
            Counter::StoreLookupStarted => &mut self.scalars.store_lookup_started,
            Counter::StoreLookupWait => &mut self.scalars.store_lookup_wait_cycles,
            Counter::StoreOrderWait => &mut self.scalars.store_order_wait_cycles,
            Counter::StoreFull => &mut self.scalars.store_full_cycles,
            Counter::ExecutionSerialized => &mut self.scalars.execution_serialized_cycles,
            Counter::StorePendingForwarded => &mut self.scalars.store_pending_forwarded,
            Counter::LoadReadyBlocked => &mut self.scalars.load_ready_blocked,
            Counter::LoadDependencyWait => &mut self.scalars.load_dependency_wait,
            Counter::ConditionalBranches => &mut self.scalars.conditional_branches,
            Counter::ConditionalRedirects => &mut self.scalars.conditional_redirects,
            Counter::Jal => &mut self.scalars.jal,
            Counter::Jalr => &mut self.scalars.jalr,
            Counter::RecoveryStarted => &mut self.scalars.recovery_started,
            Counter::RecoveryCompleted => &mut self.scalars.recovery_completed,
        };
        *field += value;
    }

    pub fn checked_edges(&self, edges: u64) -> Result<EdgeCount, &'static str> {
        self.scalars
            .edges
            .checked_add(edges)
            .map(EdgeCount)
            .ok_or("pipeline edge count overflow")
    }

    pub fn idle(&mut self, span: super::IdleSpan, edges: u64) -> Result<(), &'static str> {
        let total = self.checked_edges(edges)?;
        self.sample_edges(span, total);
        self.commit_slots[span.commit_slot as usize] += edges;
        self.scalars.load_dependency_wait += u64::from(span.dependency) * edges;
        self.scalars.execution_serialized_cycles += u64::from(span.execution_serialized) * edges;
        self.scalars.store_full_cycles += u64::from(span.store_full) * edges;
        self.scalars.store_order_wait_cycles += u64::from(span.store_order_wait) * edges;
        self.scalars.load_ready_blocked += u64::from(span.load_ready_blocked) * edges;
        self.occupancy[span.stores.min(5)] += edges;
        for (i, valid) in span.valid.into_iter().enumerate() {
            self.stages[i][usize::from(!valid)] += edges;
            if valid {
                self.stages[i][if span.waiting[i] { 4 } else { 3 }] += edges;
            }
        }
        Ok(())
    }

    fn sample_edges(&mut self, span: super::IdleSpan, total: EdgeCount) {
        let edges = total.0 - self.scalars.edges;
        self.scalars.edges = total.0;
        let front = span.frontend;
        for (histogram, count) in
            self.frontend
                .iter_mut()
                .zip([front.requests, front.slots, front.stale])
        {
            histogram[count.min(5)] += edges;
        }
        self.scalars.fetch_request_full_cycles += u64::from(front.request_full) * edges;
        self.scalars.fetch_buffer_full_cycles += u64::from(front.buffer_full) * edges;
        self.scalars.fetch_stale_cycles += u64::from(front.stale != 0) * edges;
        self.scalars.fetch_empty_cycles += u64::from(!span.front_ready) * edges;
    }

    pub fn sample(
        &mut self,
        total: EdgeCount,
        span: super::IdleSpan,
        terminal: bool,
        stores: usize,
    ) {
        self.sample_edges(span, total);
        let slot = if self.advanced[4] {
            CommitSlot::Retired
        } else if terminal {
            CommitSlot::Terminal
        } else {
            span.commit_slot
        };
        self.commit_slots[slot as usize] += 1;
        let super::IdleSpan { valid, waiting, .. } = span;
        self.occupancy[stores.min(5)] += 1;
        for i in 0..5 {
            self.stages[i][usize::from(!valid[i])] += 1;
            if valid[i] {
                let state = if self.advanced[i] {
                    2
                } else if self.flushed[i] || terminal {
                    5
                } else if waiting[i] {
                    4
                } else {
                    3
                };
                self.stages[i][state] += 1;
            }
        }
    }

    fn histogram(&mut self, name: Histogram, cycles: u64) {
        let bucket = match cycles {
            0 => panic!("zero cycle interval"),
            1 => 0,
            2 => 1,
            3 => 2,
            4 => 3,
            5..=8 => 4,
            9..=16 => 5,
            17..=32 => 6,
            33..=64 => 7,
            _ => 8,
        };
        let index = match name {
            Histogram::LoadCompletion => {
                self.scalars.load_completion_cycles += cycles;
                3
            }
            Histogram::StoreCompletion => {
                self.scalars.store_completion_cycles += cycles;
                2
            }
            Histogram::CommitGap => {
                self.scalars.commit_gap_cycles += cycles;
                0
            }
            Histogram::Recovery => {
                self.scalars.recovery_cycles += cycles;
                1
            }
        };
        self.histograms[index][bucket] += 1;
    }

    pub fn redirect(&mut self, at: u64, target_retirement: u64) {
        self.add(Counter::RecoveryStarted, 1);
        self.recoveries.push_back((target_retirement, at));
    }

    pub fn cancel_recoveries(&mut self) {
        self.recoveries.clear();
    }

    pub fn retire(&mut self, at: u64, retired: u64, period: u64, marker: bool) {
        if marker {
            self.last_commit = None;
        } else if let Some(previous) = self.last_commit.replace(at) {
            self.histogram(Histogram::CommitGap, (at - previous) / period);
        }
        while self
            .recoveries
            .front()
            .is_some_and(|(target, _)| *target == retired)
        {
            let (_, start) = self.recoveries.pop_front().expect("pending recovery");
            self.histogram(Histogram::Recovery, (at - start) / period);
            self.add(Counter::RecoveryCompleted, 1);
        }
    }

    pub fn bypass(&mut self, class: super::Class, paths: [Option<super::Bypass>; 2]) {
        use super::{Bypass, Class, ValueKind};
        let roles = match class {
            Class::Load => [2, 1],
            Class::Store => [3, 4],
            Class::Branch => [5, 6],
            Class::Jalr => [7, 1],
            _ => [0, 1],
        };
        for (path, role) in paths.into_iter().zip(roles) {
            let origin = match path {
                Some(Bypass::Mem(ValueKind::Alu)) => 0,
                Some(Bypass::Mem(ValueKind::Load)) => 1,
                Some(Bypass::Wb(ValueKind::Alu)) => 2,
                Some(Bypass::Wb(ValueKind::Load)) => 3,
                None => continue,
            };
            self.bypasses[origin][role] += 1;
        }
    }
}
