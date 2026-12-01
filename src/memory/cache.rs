//! Direct-mapped blocking cache. The caller schedules lookup/response delays and
//! transports each returned downstream request before calling complete.
use super::{Fault, Operation, ResponseResult};

#[derive(Clone, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub read_only: bool,
    pub start: u64,
    pub size_bytes: u64,
    pub line_bytes: usize,
    pub sets: usize,
    pub lookup_latency: u64,
    pub response_latency: u64,
    pub bypass_latency: u64,
    pub install_latency: u64,
    pub observe: Vec<u64>,
}

struct Line {
    address: u64,
    data: Vec<u8>,
    dirty: bool,
}

struct Demand {
    address: u64,
    operation: Operation,
}

enum Pending {
    Bypass,
    Writeback(Demand),
    Fill(Demand),
}

#[derive(Debug, PartialEq, Eq)]
pub enum Action {
    Send(u64, Operation),
    Respond(ResponseResult),
}

#[derive(Clone, Default, Debug, PartialEq, Eq, serde::Serialize)]
pub struct CacheStats {
    pub responses: u64,
    pub retries: u64,
    pub accepted: u64,
    pub rejected: u64,
    pub occupied_ticks: u64,
    pub hits: u64,
    pub misses: u64,
    pub bypasses: u64,
    pub write_allocations: u64,
    pub writebacks: u64,
    pub fill_bytes: u64,
    pub writeback_bytes: u64,
}

#[derive(Debug, snafu::Snafu)]
#[snafu(display("{message}"))]
pub struct TransferError {
    pub writeback_address: Option<u64>,
    pub message: String,
}

impl From<&str> for TransferError {
    fn from(message: &str) -> Self {
        Self {
            writeback_address: None,
            message: message.into(),
        }
    }
}

pub struct Cache {
    lines: Vec<Option<Line>>,
    bytes: usize,
    read_only: bool,
    pending: Option<Pending>,
    pub stats: CacheStats,
}

pub type L1 = Cache;

impl Cache {
    pub fn new(bytes: usize, sets: usize, read_only: bool) -> Result<Self, String> {
        if !bytes.is_power_of_two() || !sets.is_power_of_two() {
            return Err("cache line bytes and sets must be powers of two".into());
        }
        Ok(Self {
            lines: (0..sets).map(|_| None).collect(),
            bytes,
            read_only,
            pending: None,
            stats: CacheStats::default(),
        })
    }

    fn locate(&self, address: u64) -> (usize, u64, usize) {
        let offset = address as usize & (self.bytes - 1);
        let set = (address / self.bytes as u64) as usize & (self.lines.len() - 1);
        (set, address - offset as u64, offset)
    }

    pub fn observe(&self, address: u64) -> Option<u8> {
        let (set, base, offset) = self.locate(address);
        self.lines[set]
            .as_ref()
            .filter(|line| line.address == base)
            .map(|line| line.data[offset])
    }

    pub fn lookup(
        &mut self,
        address: u64,
        operation: Operation,
        cacheable: bool,
    ) -> Result<Action, String> {
        if self.pending.is_some() {
            return Err("cache lookup while a downstream transfer is outstanding".into());
        }
        if self.read_only && matches!(operation, Operation::Write { .. }) {
            return Ok(Action::Respond(ResponseResult::Fault(
                Fault::InvalidMmioAccess,
            )));
        }
        if !cacheable {
            self.stats.bypasses += 1;
            self.pending = Some(Pending::Bypass);
            return Ok(Action::Send(address, operation));
        }
        let (set, base, offset) = self.locate(address);
        if operation.size() == 0 {
            return Ok(Action::Respond(ResponseResult::Fault(Fault::ZeroSize)));
        }
        if operation.size() > self.bytes - offset {
            return Ok(Action::Respond(ResponseResult::Fault(Fault::CrossesRoute)));
        }
        if let Some(line) = &mut self.lines[set]
            && line.address == base
        {
            self.stats.hits += 1;
            return Ok(Self::access(line, offset, operation));
        }
        self.stats.misses += 1;
        self.stats.write_allocations += u64::from(matches!(operation, Operation::Write { .. }));
        let demand = Demand { address, operation };
        if let Some(line) = &self.lines[set]
            && line.dirty
        {
            self.pending = Some(Pending::Writeback(demand));
            return Ok(Action::Send(
                line.address,
                Operation::Write {
                    data: line.data.clone(),
                },
            ));
        }
        Ok(self.fill(demand))
    }

    fn access(line: &mut Line, offset: usize, operation: Operation) -> Action {
        let bytes = &mut line.data[offset..offset + operation.size()];
        Action::Respond(match operation {
            Operation::Read { .. } | Operation::Fetch { .. } => {
                ResponseResult::ReadData(bytes.to_vec())
            }
            Operation::Write { data } => {
                bytes.copy_from_slice(&data);
                line.dirty = true;
                ResponseResult::WriteAck
            }
        })
    }

    pub(super) fn waiting_for_fill(&self) -> bool {
        matches!(self.pending, Some(Pending::Fill(_)))
    }

    fn fill(&mut self, demand: Demand) -> Action {
        let (_, base, _) = self.locate(demand.address);
        self.pending = Some(Pending::Fill(demand));
        Action::Send(base, Operation::Read { size: self.bytes })
    }

    pub fn complete(&mut self, response: ResponseResult) -> Result<Action, TransferError> {
        match self
            .pending
            .take()
            .ok_or("unexpected cache downstream response")?
        {
            Pending::Bypass => Ok(Action::Respond(response)),
            Pending::Writeback(demand) => {
                let (set, _, _) = self.locate(demand.address);
                let line = self.lines[set].as_mut().expect("writeback victim");
                if response != ResponseResult::WriteAck {
                    return Err(TransferError {
                        writeback_address: Some(line.address),
                        message: format!(
                            "writeback for demand at {:#x} failed: {response:?}",
                            demand.address
                        ),
                    });
                }
                line.dirty = false;
                self.stats.writebacks += 1;
                self.stats.writeback_bytes += self.bytes as u64;
                Ok(self.fill(demand))
            }
            Pending::Fill(demand) => match response {
                ResponseResult::Fault(_) => Ok(Action::Respond(response)),
                ResponseResult::ReadData(data) if data.len() == self.bytes => {
                    let (set, base, offset) = self.locate(demand.address);
                    let line = self.lines[set].insert(Line {
                        address: base,
                        data,
                        dirty: false,
                    });
                    self.stats.fill_bytes += self.bytes as u64;
                    Ok(Self::access(line, offset, demand.operation))
                }
                _ => Err("invalid cache fill response".into()),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn observation_preserves_statistics_and_the_next_victim() {
        let mut observed = Cache::new(4, 1, false).unwrap();
        let mut control = Cache::new(4, 1, false).unwrap();
        for cache in [&mut observed, &mut control] {
            cache
                .lookup(0, Operation::Write { data: vec![9] }, true)
                .unwrap();
            cache
                .complete(ResponseResult::ReadData(vec![0; 4]))
                .unwrap();
        }
        let stats = observed.stats.clone();
        assert_eq!(observed.observe(0), Some(9));
        assert_eq!(observed.observe(4), None);
        assert_eq!(observed.stats, stats);
        let next = Operation::Read { size: 1 };
        assert_eq!(
            observed.lookup(4, next.clone(), true).unwrap(),
            control.lookup(4, next, true).unwrap()
        );
        assert_eq!(observed.stats, control.stats);
    }

    #[test]
    fn dirty_victim_survives_writeback_fault_and_failed_fill() {
        let mut cache = Cache::new(4, 1, false).unwrap();
        let read = Operation::Read { size: 1 };
        assert_eq!(
            cache
                .lookup(1, Operation::Write { data: vec![7] }, true)
                .unwrap(),
            Action::Send(0, Operation::Read { size: 4 })
        );
        assert_eq!(
            cache
                .complete(ResponseResult::ReadData(vec![0; 4]))
                .unwrap(),
            Action::Respond(ResponseResult::WriteAck)
        );
        assert_eq!(cache.observe(1), Some(7));
        for fail in [true, false] {
            assert_eq!(
                cache.lookup(4, read.clone(), true).unwrap(),
                Action::Send(
                    0,
                    Operation::Write {
                        data: vec![0, 7, 0, 0]
                    }
                )
            );
            if fail {
                assert!(
                    cache
                        .complete(ResponseResult::Fault(Fault::Unmapped))
                        .unwrap_err()
                        .writeback_address
                        == Some(0)
                );
            } else {
                assert_eq!(
                    cache.complete(ResponseResult::WriteAck).unwrap(),
                    Action::Send(4, Operation::Read { size: 4 })
                );
                assert_eq!(
                    cache
                        .complete(ResponseResult::Fault(Fault::Unmapped))
                        .unwrap(),
                    Action::Respond(ResponseResult::Fault(Fault::Unmapped))
                );
            }
        }
        assert_eq!(cache.observe(4), None);
        assert_eq!(
            cache.lookup(1, read, true).unwrap(),
            Action::Respond(ResponseResult::ReadData(vec![7]))
        );
        assert_eq!(cache.stats.writebacks, 1);
    }
}

#[cfg(test)]
mod transport_tests {
    use super::*;
    use crate::memory::{
        MemoryTarget, Request, RunLimits, Source, SourceAction, SourceEvent, StopReason, System,
        TargetCompletion,
    };
    use std::num::NonZeroU64;

    struct Burst(Vec<(u64, Operation)>);
    impl Source for Burst {
        fn request_window(&self) -> std::num::NonZeroUsize {
            std::num::NonZeroUsize::new(self.0.len().max(1)).unwrap()
        }
        fn on_event(&mut self, at: u64, event: SourceEvent) -> Vec<SourceAction> {
            match event {
                SourceEvent::Wake => self
                    .0
                    .drain(..)
                    .enumerate()
                    .map(|(i, (address, operation))| SourceAction::Send {
                        at,
                        id: i as u64,
                        address,
                        operation,
                    })
                    .collect(),
                _ => vec![],
            }
        }
    }

    struct Stop;
    impl Source for Stop {
        fn on_event(&mut self, _: u64, _: SourceEvent) -> Vec<SourceAction> {
            vec![SourceAction::Exit(0)]
        }
    }

    struct FaultRam {
        fail_fill: bool,
        fail_write: bool,
    }
    impl MemoryTarget for FaultRam {
        fn select_lane(&self, _: usize, _: &Request) -> Result<usize, Fault> {
            Ok(0)
        }
        fn service_latency(&self, _: u64, _: usize, _: &Request) -> NonZeroU64 {
            NonZeroU64::new(3).unwrap()
        }
        fn complete(&mut self, _: u64, _: usize, r: &Request) -> TargetCompletion {
            TargetCompletion::Respond(match &r.operation {
                Operation::Write { .. } if self.fail_write => {
                    ResponseResult::Fault(Fault::Unmapped)
                }
                Operation::Write { .. } => ResponseResult::WriteAck,
                _ if std::mem::take(&mut self.fail_fill) => ResponseResult::Fault(Fault::Unmapped),
                _ => ResponseResult::ReadData(vec![0; r.operation.size()]),
            })
        }
    }

    fn system(
        levels: usize,
        requests: Burst,
        ram: FaultRam,
        other_at: u64,
        other: impl Source + 'static,
    ) -> System<'static> {
        let offers = requests.0.len();
        let mut network = super::super::fabric::Network::default();
        network
            .entries
            .insert(0, super::super::fabric::Receiver::Cache(2));
        for id in 2..levels + 1 {
            network
                .entries
                .insert(id, super::super::fabric::Receiver::Cache(id + 1));
        }
        let mut system = System::new((0..levels + 2).collect())
            .unwrap()
            .with_network(network);
        system.add_source(0, 0, requests).unwrap();
        system.add_source(1, other_at, other).unwrap();
        system.add_target(0, 8, &[1], ram).unwrap();
        for level in 1..=levels {
            system
                .add_cache(
                    level + 1,
                    format!("L{level}"),
                    Config {
                        read_only: false,
                        start: 0,
                        size_bytes: 8,
                        line_bytes: 4,
                        sets: 1,
                        lookup_latency: 1,
                        response_latency: 0,
                        bypass_latency: 0,
                        install_latency: 0,
                        observe: vec![],
                    },
                    if level == 1 { offers } else { 1 },
                )
                .unwrap();
        }
        system
    }

    #[test]
    fn roi_cuts_through_two_in_flight_fills_without_resetting_the_cache() {
        struct Marker {
            boundary: Option<bool>,
        }
        impl Source for Marker {
            fn on_event(&mut self, at: u64, _: SourceEvent) -> Vec<SourceAction> {
                self.boundary = Some(at == 2);
                if at == 2 {
                    vec![SourceAction::WakeAt(6)]
                } else {
                    Vec::new()
                }
            }
            fn take_roi_boundary(&mut self) -> Option<(bool, crate::memory::Counters)> {
                self.boundary.take().map(|b| (b, Default::default()))
            }
        }
        // Misses occupy the slot over [0,4) and [4,8). Only the second
        // acceptance and first response belong to the [2,6) measurement.
        let run = system(
            1,
            Burst(vec![
                (0, Operation::Read { size: 1 }),
                (4, Operation::Read { size: 1 }),
            ]),
            FaultRam {
                fail_fill: false,
                fail_write: false,
            },
            2,
            Marker { boundary: None },
        )
        .with_trace(false)
        .run(RunLimits {
            events: 100,
            ticks: 100,
        })
        .unwrap();
        let cache = &run.region_layers[0]["cache/L1"];
        assert_eq!(
            (
                cache["accepted"],
                cache["responses"],
                cache["occupied_ticks"]
            ),
            (1, 1, 4)
        );
        assert_eq!(
            (run.caches["L1"].accepted, run.caches["L1"].responses),
            (2, 2)
        );
        assert!(run.transactions.is_empty());
    }

    #[test]
    fn drain_limit_preserves_exit_and_reports_accepted_debt() {
        for budget in [0, 100] {
            let run = system(
                1,
                Burst(vec![(0, Operation::Read { size: 1 })]),
                FaultRam {
                    fail_fill: false,
                    fail_write: false,
                },
                2,
                Stop,
            )
            .with_drain_budget(budget)
            .run(RunLimits {
                events: 100,
                ticks: 100,
            })
            .unwrap();
            assert_eq!(run.stop, StopReason::Exit(0));
            assert_eq!(run.measurement_end, 2);
            assert_eq!(run.drain_complete, budget > 0);
            assert_eq!(run.outstanding, usize::from(budget == 0));
            assert_eq!(run.tick, if budget == 0 { 2 } else { 4 });
            assert_eq!(run.layers["cache/L1"]["occupied_ticks"], 2);
            if budget == 0 {
                assert_eq!(run.transactions.len(), 2);
                assert_eq!(run.transactions[1].parent_id, Some(0));
                assert_eq!(run.transactions[1].request.address, 0);
            }
        }
    }

    #[test]
    fn fill_fault_releases_slot_and_accepted_retry_drains_after_stop() {
        let system = system(
            1,
            Burst(vec![(0, Operation::Read { size: 1 }); 3]),
            FaultRam {
                fail_fill: true,
                fail_write: false,
            },
            6,
            Stop,
        );
        let run = system
            .run(RunLimits {
                events: 100,
                ticks: 100,
            })
            .unwrap();
        assert_eq!(run.stop, StopReason::Exit(0));
        assert_eq!(run.tick, 8);
        assert_eq!(
            run.transactions[0].result,
            Some(ResponseResult::Fault(Fault::Unmapped))
        );
        assert_eq!(
            run.transactions[1].result,
            Some(ResponseResult::ReadData(vec![0]))
        );
        assert_eq!(run.transactions[2].accepted_at, None);
        assert_eq!(run.caches["L1"].fill_bytes, 4);
    }

    #[test]
    fn rejected_fill_retries_without_repeating_demand_or_installation() {
        let read = Burst(vec![(0, Operation::Read { size: 1 })]);
        let competing = Burst(vec![(4, Operation::Read { size: 1 })]);
        let system = system(
            1,
            read,
            FaultRam {
                fail_fill: false,
                fail_write: false,
            },
            0,
            competing,
        );
        let run = system
            .run(RunLimits {
                events: 100,
                ticks: 100,
            })
            .unwrap();
        assert_eq!(run.stop, StopReason::Idle);
        assert_eq!((run.stats.rejected, run.stats.retries, run.tick), (1, 1, 6));
        assert_eq!(run.stats.accepted, 2);
        let cache = &run.caches["L1"];
        assert_eq!((cache.accepted, cache.misses, cache.fill_bytes), (1, 1, 4));
    }

    #[test]
    fn mmio_reads_bypass_cache_and_sample_each_completion() {
        let mut system = system(
            1,
            Burst(vec![
                (16, Operation::Read { size: 8 }),
                (16, Operation::Read { size: 8 }),
            ]),
            FaultRam {
                fail_fill: false,
                fail_write: false,
            },
            100,
            Burst(vec![]),
        );
        system
            .add_target(
                16,
                16,
                &[1],
                crate::timer::Mmio {
                    timer: std::rc::Rc::new(std::cell::RefCell::new(crate::timer::Timer::new(
                        NonZeroU64::new(1).unwrap(),
                    ))),
                    latency: NonZeroU64::new(3).unwrap(),
                },
            )
            .unwrap();
        let run = system
            .run(RunLimits {
                events: 100,
                ticks: 100,
            })
            .unwrap();
        assert_eq!(
            run.transactions[0].result,
            Some(ResponseResult::ReadData(4u64.to_le_bytes().to_vec()))
        );
        assert_eq!(
            run.transactions[1].result,
            Some(ResponseResult::ReadData(8u64.to_le_bytes().to_vec()))
        );
        let cache = &run.caches["L1"];
        assert_eq!(
            (cache.bypasses, cache.hits, cache.misses, cache.fill_bytes),
            (2, 0, 0, 0)
        );
    }

    #[test]
    fn writeback_fault_while_draining_preserves_exit_and_measurement() {
        let requests = Burst(vec![
            (0, Operation::Write { data: vec![1] }),
            (4, Operation::Read { size: 1 }),
        ]);
        let system = system(
            1,
            requests,
            FaultRam {
                fail_fill: false,
                fail_write: true,
            },
            6,
            Stop,
        );
        let run = system
            .run(RunLimits {
                events: 100,
                ticks: 100,
            })
            .unwrap();
        assert_eq!(run.stop, StopReason::Exit(0));
        assert_eq!(run.measurement_end, 6);
        assert!(!run.drain_complete);
        let error = run.failure.unwrap();
        assert_eq!(
            (error.component.as_str(), error.source, error.id),
            ("L1", 0, 1)
        );
        assert_eq!((error.address, error.writeback_address), (4, Some(0)));
        assert!(!run.transactions.is_empty());
    }
    #[test]
    fn nested_fill_debt_survives_hard_budget_and_drains_on_stop() {
        for hard in [true, false] {
            let run = system(
                2,
                Burst(vec![(0, Operation::Read { size: 1 })]),
                FaultRam {
                    fail_fill: true,
                    fail_write: false,
                },
                3,
                Stop,
            )
            .run(RunLimits {
                events: 200,
                ticks: if hard { 2 } else { 100 },
            })
            .unwrap();
            if hard {
                assert_eq!(run.stop, StopReason::TickLimit);
                assert_eq!(run.transactions.len(), 3);
                assert_eq!(run.transactions[2].parent_source, Some(2));
                assert_eq!(
                    run.transactions[2].parent_id,
                    Some(run.transactions[1].request.id)
                );
                assert!(!run.drain_complete);
            } else {
                assert_eq!(run.stop, StopReason::Exit(0));
                assert_eq!((run.measurement_end, run.tick), (3, 5));
                assert!(run.drain_complete);
                assert_eq!(
                    run.transactions[0].result,
                    Some(ResponseResult::Fault(Fault::Unmapped))
                );
            }
        }
    }

    #[test]
    fn nested_writeback_fault_identifies_shared_cache_after_exit() {
        let run = system(
            2,
            Burst(vec![
                (0, Operation::Write { data: vec![1] }),
                (4, Operation::Read { size: 1 }),
            ]),
            FaultRam {
                fail_fill: false,
                fail_write: true,
            },
            8,
            Stop,
        )
        .run(RunLimits {
            events: 200,
            ticks: 100,
        })
        .unwrap();
        assert_eq!(run.stop, StopReason::Exit(0));
        assert!(!run.drain_complete);
        let failure = run.failure.unwrap();
        assert_eq!(failure.component, "L2");
        assert_eq!(failure.writeback_address, Some(0));
        assert_eq!(run.measurement_end, 8);
    }
}
