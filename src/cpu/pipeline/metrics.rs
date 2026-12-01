use crate::memory::Counters;
use std::collections::VecDeque;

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

pub(super) enum Counter {
    Edges,
    LoadDependencyWait,
    LoadReadyBlocked,
    ConditionalBranches,
    ConditionalRedirects,
    Jal,
    Jalr,
    RecoveryStarted,
    RecoveryCompleted,
}

enum Histogram {
    CommitGap,
    Recovery,
}

#[derive(Default)]
pub(super) struct Metrics {
    scalars: Scalars,
    stages: [[u64; 6]; 5],
    bypasses: [[u64; 8]; 4],
    histograms: [[u64; 9]; 2],
    pub advanced: [bool; 5],
    pub flushed: [bool; 5],
    pub wb_write: Option<(usize, bool)>,
    last_commit: Option<u64>,
    recoveries: VecDeque<(u64, u64)>,
}

#[derive(Default, serde::Serialize)]
struct Scalars {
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
        for (name, counts) in ["commit_gap", "recovery"].iter().zip(self.histograms) {
            for (bucket, value) in BUCKETS.iter().zip(counts) {
                counters.insert(format!("pipeline.{name}.{bucket}"), value);
            }
        }
        counters
    }

    pub fn add(&mut self, key: Counter, value: u64) {
        let field = match key {
            Counter::Edges => &mut self.scalars.edges,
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

    pub fn sample(&mut self, valid: [bool; 5], waiting: [bool; 5], terminal: bool) {
        self.add(Counter::Edges, 1);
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

    pub fn bypass(&mut self, instruction: u32, mem_write: Option<(usize, bool)>) {
        let roles = match instruction & 127 {
            0x03 => [2, 1],
            0x23 => [3, 4],
            0x63 => [5, 6],
            0x67 => [7, 1],
            _ => [0, 1],
        };
        for (source, role) in crate::riscv::source_registers(instruction)
            .into_iter()
            .zip(roles)
        {
            let Some(source) = source.filter(|r| *r != 0) else {
                continue;
            };
            let origin = if let Some((_, load)) = mem_write.filter(|(rd, _)| *rd == source) {
                Some(usize::from(load))
            } else if let Some((_, load)) = self.wb_write.filter(|(rd, _)| *rd == source) {
                Some(2 + usize::from(load))
            } else {
                None
            };
            if let Some(origin) = origin {
                self.bypasses[origin][role] += 1;
            }
        }
    }
}
