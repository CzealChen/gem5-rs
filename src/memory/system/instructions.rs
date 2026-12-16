use super::*;

pub(super) struct InstructionSync {
    pub source: SourceId,
    pub id: u64,
    remaining: VecDeque<SourceId>,
    current: Option<(SourceId, cache::DirtyScan)>,
    pub write: Option<usize>,
    pub scheduled: bool,
}

impl InstructionSync {
    pub fn new(source: SourceId, id: u64, order: &[SourceId]) -> Self {
        Self {
            source,
            id,
            remaining: order.iter().copied().collect(),
            current: None,
            write: None,
            scheduled: false,
        }
    }
}

pub(super) enum InstructionEvent {
    Step,
    Complete,
}

impl From<InstructionEvent> for Event {
    fn from(event: InstructionEvent) -> Self {
        Event::Model(ModelEvent::Instruction(event))
    }
}

impl InstructionEvent {
    pub(super) fn deliver(self, system: &mut System<'_>) -> Result<(), String> {
        match self {
            Self::Step => {
                system
                    .instruction_sync
                    .as_mut()
                    .expect("pending sync")
                    .scheduled = false;
                Ok(())
            }
            Self::Complete => {
                let InstructionSync { source, id, .. } = system
                    .instruction_sync
                    .take()
                    .expect("pending instruction synchronization");
                if system.stopping.is_some() {
                    return Ok(());
                }
                system.notify(
                    source,
                    SourceEvent::Response(Response {
                        source,
                        id,
                        result: ResponseResult::WriteAck,
                    }),
                )
            }
        }
    }
}

impl System<'_> {
    pub(super) fn advance_instruction_sync(&mut self) -> Result<(), String> {
        if self.failure.is_some() || !self.live.values().all(BTreeMap::is_empty) {
            return Ok(());
        }
        let sync = self
            .instruction_sync
            .as_mut()
            .expect("pending instruction synchronization");
        let now = self.queue.now().0;
        if let Some((port, scan)) = &mut sync.current {
            let port = *port;
            let cache = self.caches.get_mut(&port).unwrap();
            if let Some((address, data)) = cache.model.next_dirty(scan) {
                let at = cache.data_ready(now)?.max(
                    now.checked_add(1)
                        .ok_or("instruction writeback tick overflow")?,
                );
                let id = self.next_tx as u64;
                let tx = self.reserve(
                    Request {
                        source: port,
                        initiator: None,
                        id,
                        address: crate::address::PhysicalAddress(address),
                        operation: Operation::Write { data },
                        priority: 0,
                    },
                    at,
                )?;
                let sync = self.instruction_sync.as_mut().unwrap();
                sync.write = Some(tx);
                sync.scheduled = true;
                self.queue.schedule(Tick(at), SOURCE, Event::Arrival(tx))?;
                return Ok(());
            }
            cache.model.invalidate_clean();
            sync.current = None;
        }
        if let Some(port) = sync.remaining.pop_front() {
            sync.current = Some((port, cache::DirtyScan::default()));
            sync.scheduled = true;
            let cache = self.caches.get_mut(&port).unwrap();
            let at = cache.tag_ready(now, cache_port::TagAccess::Scan)?;
            self.queue
                .schedule(Tick(at), COMPLETE, InstructionEvent::Step.into())?;
        } else {
            sync.scheduled = true;
            let next = now.checked_add(1).ok_or("instruction sync tick overflow")?;
            let at = self
                .clocks
                .get(&sync.source)
                .map_or(Some(next), |clock| {
                    clock.edge_at_or_after(Tick(next)).map(|t| t.0)
                })
                .ok_or("instruction sync edge overflow")?;
            self.queue
                .schedule(Tick(at), RESPOND, InstructionEvent::Complete.into())?;
        }
        Ok(())
    }

    pub(super) fn finish_instruction_write(&mut self, tx: usize) -> Result<(), String> {
        let TrackedTransaction {
            mut record,
            cache_receiver,
        } = self
            .transactions
            .remove(&tx)
            .expect("instruction writeback");
        let port = record.request.source;
        record.delivered_at = Some(self.queue.now().0);
        record.delivery_order = Some(self.deliveries);
        self.deliveries += 1;
        self.finish_live(port, record.request.id);
        if record.result == Some(ResponseResult::WriteAck) {
            let sync = self.instruction_sync.as_mut().unwrap();
            let (_, scan) = sync.current.as_ref().expect("active instruction scan");
            self.caches
                .get_mut(&port)
                .unwrap()
                .model
                .acknowledge_sync_write(scan, &record.request);
            sync.write = None;
            sync.scheduled = false;
        } else {
            let sync = self.instruction_sync.as_ref().unwrap();
            self.failure = Some(RunFailure {
                component: "instruction_sync".into(),
                source: sync.source,
                id: sync.id,
                address: record.request.address.0,
                writeback_address: Some(record.request.address.0),
                message: format!("{:?}", record.result),
            });
            self.stopping.get_or_insert(StopReason::SimulationError);
        }
        if self.trace {
            self.completed_transfers.push(record);
        }
        if let Some(receiver) = cache_receiver {
            self.release_cache(receiver)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::num::NonZeroU64;

    struct Writer;
    impl Source for Writer {
        fn on_event(&mut self, at: u64, event: SourceEvent) -> Vec<SourceAction> {
            match event {
                SourceEvent::Wake => vec![SourceAction::Send {
                    at,
                    id: 0,
                    address: crate::address::PhysicalAddress(0),
                    operation: Operation::Write { data: vec![42] },
                }],
                SourceEvent::Response(Response {
                    id: 0,
                    result: ResponseResult::WriteAck,
                    ..
                }) => vec![SourceAction::SynchronizeInstructions { id: 1 }],
                SourceEvent::Response(_) => {
                    panic!("unexpected synchronization response after failure or exit")
                }
            }
        }
    }

    #[test]
    fn synchronization_preserves_stores_arriving_during_dirty_writeback() {
        struct Stores;
        impl Source for Stores {
            fn on_event(&mut self, at: u64, event: SourceEvent) -> Vec<SourceAction> {
                let store = |id, address, value| SourceAction::Send {
                    at,
                    id,
                    address: crate::address::PhysicalAddress(address),
                    operation: Operation::Write { data: vec![value] },
                };
                match event {
                    SourceEvent::Wake if at == 0 => vec![store(0, 0, 1)],
                    SourceEvent::Wake => vec![store(3, 4, 3)],
                    SourceEvent::Response(r) => {
                        assert_eq!(r.result, ResponseResult::WriteAck);
                        match r.id {
                            0 => vec![store(1, 4, 2)],
                            1 => vec![
                                SourceAction::SynchronizeInstructions { id: 2 },
                                SourceAction::WakeAt(at + 16),
                            ],
                            3 => vec![store(4, 0, 4)],
                            4 => vec![],
                            2 => vec![SourceAction::FinishInput],
                            _ => unreachable!(),
                        }
                    }
                }
            }
        }
        let mut network = fabric::Network::default();
        network.entries.insert(0, Receiver::Cache(1));
        network.entries.insert(1, Receiver::Target(0));
        let mut system = System::new(vec![0, 1]).unwrap().with_network(network);
        let cfg = serde_json::from_value(serde_json::json!({
            "read_only":false,"start":0,"size_bytes":8,"line_bytes":4,"sets":2,
            "lookup_latency":1,"response_latency":0,"bypass_latency":0,"install_latency":0,"observe":[0,4]
        })).unwrap();
        system.add_cache(1, "data".into(), cfg, 1).unwrap();
        system
            .mount(Route {
                base: 0,
                target: Target::FixedRam {
                    size_bytes: 8,
                    latency: 10,
                    capacity: 1,
                    bandwidth: None,
                    issue_interval: Tick(0),
                },
            })
            .unwrap();
        system.add_source(0, 0, Stores).unwrap();
        let run = system
            .run(RunLimits {
                events: 200,
                ticks: 1000,
            })
            .unwrap();
        assert!(run.drain_complete);
        let writes: Vec<_> = run
            .cache_transfers
            .iter()
            .filter_map(|t| match &t.request.operation {
                Operation::Write { data } => Some((t.request.address.0, data[0])),
                _ => None,
            })
            .collect();
        assert_eq!(writes, [(0, 1), (4, 2), (0, 4), (4, 3)]);
        assert_eq!(run.observations["data"], [(0, 4, 4), (4, 3, 3)]);
        assert_eq!(run.caches["data"].writebacks, 4);
    }

    #[test]
    fn exit_drains_instruction_writes_without_resuming_the_stopped_source() {
        struct Exit;
        impl Source for Exit {
            fn on_event(&mut self, _: u64, _: SourceEvent) -> Vec<SourceAction> {
                vec![SourceAction::Exit(0)]
            }
        }
        for stop in [4, 5, 7, 9] {
            let mut network = fabric::Network::default();
            network.entries.insert(0, Receiver::Cache(1));
            network.entries.insert(1, Receiver::Target(0));
            let mut system = System::new(vec![0, 1, 2]).unwrap().with_network(network);
            let cfg = serde_json::from_value(serde_json::json!({
                "read_only":false,"start":0,"size_bytes":8,"line_bytes":4,"sets":1,
                "lookup_latency":1,"response_latency":0,"bypass_latency":0,"install_latency":0,"observe":[0]
            })).unwrap();
            system.add_cache(1, "data".into(), cfg, 1).unwrap();
            system
                .mount(Route {
                    base: 0,
                    target: Target::FixedRam {
                        size_bytes: 8,
                        latency: 3,
                        capacity: 1,
                        bandwidth: None,
                        issue_interval: Tick(0),
                    },
                })
                .unwrap();
            system.add_source(0, 0, Writer).unwrap();
            system.add_source(2, stop, Exit).unwrap();
            let run = system
                .run(RunLimits {
                    events: 100,
                    ticks: 100,
                })
                .unwrap();
            assert_eq!(run.stop, StopReason::Exit(0));
            assert_eq!(run.measurement_end, stop);
            assert_eq!(run.tick, 10);
            assert_eq!(run.observations["data"], [(0, 42, 42)]);
            assert_eq!(run.caches["data"].writebacks, 1);
            assert!(run.drain_complete);
            assert_eq!(run.outstanding, 0);
        }
    }

    struct FailingRam;
    impl FixedDevice for FailingRam {
        fn select_lane(&self, _: usize, _: &Request) -> Result<usize, Fault> {
            Ok(0)
        }
        fn service_latency(&self, _: Tick, _: usize, _: &Request) -> NonZeroU64 {
            NonZeroU64::new(3).unwrap()
        }
        fn complete(&mut self, _: Tick, _: usize, request: &Request) -> TargetCompletion {
            TargetCompletion::Respond(match request.operation {
                Operation::Read { size } => ResponseResult::ReadData(vec![0; size].into()),
                _ => ResponseResult::Fault(Fault::Unmapped),
            })
        }
    }

    #[test]
    fn dirty_instruction_writeback_failure_preserves_sync_responsibility() {
        for shared in [false, true] {
            let mut network = fabric::Network::default();
            network.entries.insert(0, Receiver::Cache(1));
            network.entries.insert(1, Receiver::Target(0));
            if shared {
                network.entries.insert(1, Receiver::Cache(2));
                network.entries.insert(2, Receiver::Target(0));
            }
            let mut system = System::new(if shared { vec![0, 1, 2] } else { vec![0, 1] })
                .unwrap()
                .with_network(network);
            let cfg: cache::Config = serde_json::from_value(serde_json::json!({
            "read_only":false,"start":0,"size_bytes":8,"line_bytes":4,"sets":1,
            "lookup_latency":1,"response_latency":0,"bypass_latency":0,"install_latency":0,"observe":[]
        })).unwrap();
            if shared {
                system
                    .add_cache(2, "shared".into(), cfg.clone(), 1)
                    .unwrap();
            }
            system.add_cache(1, "data".into(), cfg, 1).unwrap();
            system
                .mount(crate::memory::MemoryMount::device(
                    crate::address::PhysicalAddress(0),
                    8,
                    FixedTarget::new(&[1], FailingRam).unwrap(),
                ))
                .unwrap();
            system.add_source(0, 0, Writer).unwrap();
            let result = system
                .run(RunLimits {
                    events: 1000,
                    ticks: 1000,
                })
                .unwrap();
            assert!(matches!(result.stop, StopReason::SimulationError));
            let failure = result.failure.unwrap();
            assert_eq!(
                (
                    failure.component.as_str(),
                    failure.source,
                    failure.id,
                    failure.writeback_address
                ),
                ("instruction_sync", 0, 1, Some(0))
            );
            assert!(!result.drain_complete);
            assert_eq!(result.outstanding, 1);
        }
    }
}
