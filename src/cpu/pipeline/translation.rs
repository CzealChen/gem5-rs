use super::*;
use std::collections::{BTreeMap, VecDeque};

#[derive(Default, serde::Serialize, serde::Deserialize)]
pub(super) struct FetchTranslations {
    pub(super) lookups: VecDeque<(u64, u64, u64)>,
    #[serde(skip)]
    walks: BTreeMap<u64, (u64, Walk)>,
}

impl FetchTranslations {
    pub(super) fn walking(&self) -> bool {
        !self.walks.is_empty()
    }
}

impl FiveStageCore {
    fn lookup_fetch(&mut self, pc: u64, at: u64) -> Translation {
        if self.fetch_translations.walks.values().any(|(token, walk)| {
            walk.same_base_page(VirtualAddress(pc)) && self.frontend.live(*token)
        }) {
            return Translation::Busy;
        }
        self.arch.fetch_translation(pc, at)
    }

    pub(super) fn start_fetch(
        &mut self,
        at: u64,
        pc: u64,
        prediction: Prediction,
        ready_at: crate::clock::Tick,
        actions: &mut Vec<SourceAction>,
    ) {
        let Some(ready) = self
            .arch
            .lookup_tick(at, self.cycle, riscv::AccessKind::Fetch)
        else {
            actions.push(SourceAction::Stop("fetch lookup tick overflow".into()));
            return;
        };
        let token = self.requests.allocate();
        if at == ready {
            let result = self.lookup_fetch(pc, at);
            if let Translation::Fault(fault) = result {
                self.frontend.push(
                    token,
                    pc,
                    prediction,
                    ready_at,
                    Some(isa_fault(fault, None)),
                );
                return;
            }
            self.frontend.push(token, pc, prediction, ready_at, None);
            if !self.finish_fetch_lookup(at, token, result, actions) {
                self.fetch_translations
                    .lookups
                    .push_back((token, pc, ready));
            }
        } else {
            self.frontend.push(token, pc, prediction, ready_at, None);
            self.fetch_translations
                .lookups
                .push_back((token, pc, ready));
        }
    }

    pub(super) fn advance_fetch_lookups(&mut self, at: u64, actions: &mut Vec<SourceAction>) {
        for _ in 0..self.fetch_translations.lookups.len() {
            let (token, pc, ready) = self.fetch_translations.lookups.pop_front().unwrap();
            if !self.frontend.live(token) {
                assert!(self.frontend.discard(token));
                self.timing.discarded_fetches += 1;
                continue;
            }
            if at >= ready {
                let result = self.lookup_fetch(pc, at);
                if self.finish_fetch_lookup(at, token, result, actions) {
                    continue;
                }
            }
            self.fetch_translations
                .lookups
                .push_back((token, pc, ready));
        }
    }

    fn finish_fetch_lookup(
        &mut self,
        at: u64,
        token: u64,
        translation: Translation,
        actions: &mut Vec<SourceAction>,
    ) -> bool {
        match translation {
            Translation::Physical(pa) => actions.push(SourceAction::Send {
                at,
                id: token,
                address: pa,
                operation: Operation::Fetch { size: 4 },
            }),
            Translation::Fault(fault) => {
                self.frontend
                    .complete(token, false, |_| Err(isa_fault(fault, None)));
            }
            Translation::Walk(walk, pa, op) => {
                self.fetch_translations
                    .walks
                    .insert(self.requests.next_id, (token, walk));
                actions.push(self.requests.send(at, pa, op));
            }
            Translation::Busy => return false,
            Translation::Stale => {
                assert!(self.frontend.discard(token));
                self.timing.discarded_fetches += 1;
            }
        }
        true
    }

    pub(super) fn translate_data(
        &mut self,
        at: u64,
        pending: Pending,
        ready: u64,
        wb: Option<&ResultSlot>,
        actions: &mut Vec<SourceAction>,
    ) -> Mem {
        if at < ready {
            return Mem::Lookup(pending, ready);
        }
        let translation = self.arch.data_translation(&pending, at);
        self.finish_data_lookup(at, pending, translation, wb, actions)
    }

    fn finish_data_lookup(
        &mut self,
        at: u64,
        pending: Pending,
        translation: Translation,
        wb: Option<&ResultSlot>,
        actions: &mut Vec<SourceAction>,
    ) -> Mem {
        match translation {
            Translation::Physical(pa) => self.issue_memory(at, pending, pa, wb, actions),
            Translation::Walk(walk, pa, op) => {
                let id = self.requests.next_id;
                actions.push(self.requests.send(at, pa, op));
                Mem::Walk(id, walk, pending)
            }
            Translation::Fault(fault) => Mem::Ready(ResultSlot::Fault(isa_fault(fault, None))),
            Translation::Busy | Translation::Stale => Mem::Lookup(pending, at),
        }
    }

    pub(super) fn finish_walk_request(
        &mut self,
        at: u64,
        id: u64,
        response: Option<&ResponseResult>,
        actions: &mut Vec<SourceAction>,
    ) -> bool {
        if let Some((token, walk)) = self.fetch_translations.walks.remove(&id) {
            let machine = self.arch.machine.as_mut().unwrap();
            let translation = if let Some(result) = response
                && !self.stopped
                && self.frontend.live(token)
            {
                machine.resume_walk(walk, result, at)
            } else {
                machine.cancel_walk(walk, response, at);
                Translation::Stale
            };
            self.finish_fetch_lookup(at, token, translation, actions);
            return true;
        }
        if matches!(self.stages.memory.current(), Some(Mem::Walk(expected, ..)) if *expected == id)
        {
            let Some(Mem::Walk(_, walk, pending)) = self.stages.memory.current_mut().take() else {
                unreachable!()
            };
            let machine = self.arch.machine.as_mut().unwrap();
            if let Some(result) = response
                && !self.stopped
            {
                let translation = machine.resume_walk(walk, result, at);
                let wb = self.stages.wb.current_mut().take();
                let next = self.finish_data_lookup(at, pending, translation, wb.as_ref(), actions);
                *self.stages.wb.current_mut() = wb;
                *self.stages.memory.current_mut() = Some(next);
            } else {
                machine.cancel_walk(walk, response, at);
            }
            return true;
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::machine::{CounterValues, Machine, Sv39Config};
    use std::num::NonZeroUsize;

    fn fetching(pc: u64, latency: u32) -> FiveStageCore {
        let mut arch = ArchState::new(pc, 0);
        arch.machine = Some(supervisor_config(
            false,
            Sv39Config {
                instruction_lookup_cycles: latency,
                ..Default::default()
            },
        ));
        FiveStageCore::configured(
            arch,
            crate::clock::CpuClock::new(crate::clock::Tick(1)).unwrap(),
            PipelineConfig {
                fetch_depth: 4.try_into().unwrap(),
                ..Default::default()
            },
        )
    }

    #[test]
    fn same_page_fetches_recheck_the_itlb_after_one_walk() {
        for latency in [0, 2] {
            let mut cpu = fetching(0x4000, latency);
            for at in 0..=4 {
                cpu.on_event(at, SourceEvent::Wake);
            }
            assert_eq!(cpu.fetch_translations.walks.len(), 1);
            assert_eq!(cpu.fetch_translations.lookups.len(), 3);
            let id = *cpu.fetch_translations.walks.keys().next().unwrap();
            let mut actions = cpu.on_event(
                5,
                SourceEvent::Response(crate::memory::Response {
                    source: 0,
                    id,
                    result: ResponseResult::ReadData(0x4bu64.to_le_bytes().to_vec().into()),
                }),
            );
            actions.extend(cpu.on_event(5, SourceEvent::Wake));
            let fetches: Vec<_> = actions
                .iter()
                .filter_map(|action| match action {
                    SourceAction::Send {
                        address,
                        operation: Operation::Fetch { .. },
                        ..
                    } => Some(address.0),
                    _ => None,
                })
                .collect();
            assert_eq!(fetches, [0x4000, 0x4004, 0x4008, 0x400c]);
            let counters = cpu.cpu_counters(5).unwrap();
            assert_eq!(counters["ptw_pte_reads"], 1);
            assert_eq!(counters["itlb_misses"], 1);
            assert_eq!(counters["itlb_hits"], 3);
        }
    }

    #[test]
    fn independent_pages_and_redirected_streams_can_use_the_other_walker() {
        for redirect in [false, true] {
            let mut cpu = fetching(0x4ffc, 0);
            cpu.on_event(0, SourceEvent::Wake);
            if redirect {
                cpu.flush_pipeline(0x4000);
            }
            cpu.on_event(1, SourceEvent::Wake);
            assert_eq!(cpu.fetch_translations.walks.len(), 2);
            assert_eq!(cpu.cpu_counters(1).unwrap()["ptw_started"], 2);
        }
    }

    #[test]
    fn overlapping_walk_ticks_reject_overflow_on_completion_and_cancellation() {
        for cancel in [false, true] {
            for extra in [0, 1] {
                let mut cpu = fetching(0x4ffc, 0);
                cpu.on_event(0, SourceEvent::Wake);
                cpu.on_event(1, SourceEvent::Wake);
                let ids: Vec<_> = cpu.fetch_translations.walks.keys().copied().collect();
                assert_eq!(ids.len(), 2);
                let at = 1u64 << 63;
                let response = |id| {
                    SourceEvent::Response(crate::memory::Response {
                        source: 0,
                        id,
                        result: ResponseResult::ReadData(0x4bu64.to_le_bytes().into()),
                    })
                };
                cpu.on_event(at, response(ids[0]));
                assert_eq!(cpu.cpu_counters(at).unwrap()["ptw_ticks"], at);
                if cancel {
                    cpu.on_stop();
                }
                cpu.on_event(at + extra, response(ids[1]));
                let snapshot = cpu.cpu_counters(at + extra);
                if extra == 0 {
                    let counts = snapshot.unwrap();
                    assert_eq!(counts["ptw_ticks"], u64::MAX);
                    assert_eq!(counts["ptw_stale"], u64::from(cancel));
                    let machine = cpu.arch.machine.as_ref().unwrap();
                    assert!(machine.checkpoint_ready());
                    let saved = serde_json::to_value(machine).unwrap();
                    let restored: Machine = serde_json::from_value(saved).unwrap();
                    assert_eq!(
                        restored.translation_counters().unwrap()["ptw_ticks"],
                        u64::MAX
                    );
                } else {
                    assert_eq!(
                        snapshot.unwrap_err(),
                        "page table walk tick counter overflow"
                    );
                    assert!(!cpu.arch.machine.as_ref().unwrap().checkpoint_ready());
                }
            }
        }
    }

    #[test]
    fn repeated_fetch_misses_leave_capacity_for_an_independent_load() {
        let mut cpu = fetching(0x4000, 0);
        cpu.on_event(0, SourceEvent::Wake);
        cpu.on_event(1, SourceEvent::Wake);
        let prediction = cpu.predictor.lookup(0x3ffc);
        *cpu.stages.execute.current_mut() =
            Some((0x3ffc, prediction, Ok(Decoded::new(0x00013083))));
        cpu.arch.registers[2] = 0x40000000;
        let actions = cpu.on_event(2, SourceEvent::Wake);
        assert!(
            !actions
                .iter()
                .any(|action| matches!(action, SourceAction::Send { .. }))
        );
        let actions = cpu.on_event(3, SourceEvent::Wake);
        assert!(actions.iter().any(|action| matches!(
            action,
            SourceAction::Send {
                at: 3,
                address: PhysicalAddress(0x1008),
                operation: Operation::PageTableRead,
                ..
            }
        )));
        let counters = cpu.cpu_counters(3).unwrap();
        assert_eq!(counters["itlb_misses"], 1);
        assert_eq!(counters["dtlb_misses"], 1);
    }

    #[test]
    fn fetch_and_load_start_page_walks_on_the_configured_edges() {
        for (instruction, data) in [(0, 4), (4, 0), (2, 3), (3, 2)] {
            let mut arch = ArchState::new(0x4000, 0x40000000);
            arch.machine = Some(supervisor_config(
                false,
                Sv39Config {
                    instruction_lookup_cycles: instruction,
                    data_lookup_cycles: data,
                    ..Default::default()
                },
            ));
            let mut cpu = FiveStageCore::new(
                arch,
                crate::clock::CpuClock::new(crate::clock::Tick(7)).unwrap(),
            );
            let prediction = cpu.predictor.lookup(0x4000);
            *cpu.stages.execute.current_mut() =
                Some((0x4000, prediction, Ok(Decoded::new(0x00013083))));
            cpu.fetch_pc = 0x4004;
            let mut reads = Vec::new();
            for edge in 0..=4 {
                for action in cpu.on_event(edge * 7, SourceEvent::Wake) {
                    if let SourceAction::Send {
                        at,
                        address,
                        operation: Operation::PageTableRead,
                        ..
                    } = action
                    {
                        reads.push((address.0, at));
                    }
                }
            }
            reads.sort_unstable();
            assert_eq!(
                reads,
                [
                    (0x1000, 7 * u64::from(instruction)),
                    (0x1008, 7 * u64::from(data))
                ]
            );
        }
    }

    #[test]
    fn stopped_lookups_release_capacity_without_waiting_for_a_bus_response() {
        let mut cpu = fetching(0x4000, 8);
        for at in 0..4 {
            let actions = cpu.on_event(at, SourceEvent::Wake);
            assert!(
                !actions
                    .iter()
                    .any(|action| matches!(action, SourceAction::Send { .. }))
            );
        }
        assert!(!cpu.frontend.has_capacity(4, 4));
        cpu.on_stop();
        assert_eq!(cpu.cpu_counters(4).unwrap()["discarded_fetches"], 4);
        assert!(cpu.frontend.has_capacity(1, 1));
    }

    #[test]
    fn redirect_releases_a_queued_lookup_before_issuing_the_target() {
        let mut arch = ArchState::new(0x4000, 0);
        arch.machine = Some(supervisor_config(
            false,
            Sv39Config {
                instruction_lookup_cycles: 3,
                ..Default::default()
            },
        ));
        let mut cpu = FiveStageCore::new(
            arch,
            crate::clock::CpuClock::new(crate::clock::Tick(1)).unwrap(),
        );
        cpu.on_event(0, SourceEvent::Wake);
        cpu.flush_pipeline(0x5000);
        cpu.on_event(1, SourceEvent::Wake);
        assert_eq!(cpu.fetch_translations.lookups.len(), 1);
        let (_, pc, ready) = cpu.fetch_translations.lookups[0];
        assert_eq!((pc, ready), (0x5000, 4));
        assert_eq!(cpu.timing.discarded_fetches, 1);
    }

    #[test]
    fn queued_fetch_gets_the_released_walker_before_a_new_lookup() {
        let mut arch = ArchState::new(0x4000, 0);
        arch.machine = Some(supervisor_config(
            false,
            Sv39Config {
                instruction_lookup_cycles: 0,
                walkers: NonZeroUsize::MIN,
                ..Default::default()
            },
        ));
        let mut cpu = FiveStageCore::configured(
            arch,
            crate::clock::CpuClock::new(crate::clock::Tick(1)).unwrap(),
            PipelineConfig {
                fetch_depth: 4.try_into().unwrap(),
                ..Default::default()
            },
        );
        cpu.on_event(0, SourceEvent::Wake);
        let id = *cpu.fetch_translations.walks.keys().next().unwrap();
        cpu.on_event(1, SourceEvent::Wake);
        let (waiting, pc, _) = cpu.fetch_translations.lookups[0];
        assert_eq!(pc, 0x4004);
        cpu.on_event(
            2,
            SourceEvent::Response(crate::memory::Response {
                source: 0,
                id,
                result: ResponseResult::ReadData(0u64.to_le_bytes().to_vec().into()),
            }),
        );
        cpu.on_event(2, SourceEvent::Wake);
        assert_eq!(cpu.fetch_translations.walks.len(), 1);
        assert_eq!(
            cpu.fetch_translations.walks.values().next().unwrap().0,
            waiting
        );
        assert_eq!(cpu.fetch_translations.lookups[0].1, 0x4008);
        let (_, _, Err(first)) = cpu.stages.decode.current().as_ref().unwrap() else {
            panic!()
        };
        assert_eq!((first.pc, first.addr), (0x4000, Some(0x4000)));
        let id = *cpu.fetch_translations.walks.keys().next().unwrap();
        cpu.on_event(
            3,
            SourceEvent::Response(crate::memory::Response {
                source: 0,
                id,
                result: ResponseResult::ReadData(0u64.to_le_bytes().to_vec().into()),
            }),
        );
        cpu.on_event(3, SourceEvent::Wake);
        let (_, _, Err(second)) = cpu.stages.decode.current().as_ref().unwrap() else {
            panic!()
        };
        assert_eq!((second.pc, second.addr), (0x4004, Some(0x4004)));
    }

    fn supervisor(interrupt_pending: bool) -> Machine {
        supervisor_config(
            interrupt_pending,
            Sv39Config {
                instruction_lookup_cycles: 0,
                ..Default::default()
            },
        )
    }

    fn supervisor_config(interrupt_pending: bool, config: Sv39Config) -> Machine {
        let mut machine = Machine::with_sv39(config);
        let mut registers = [0; 32];
        let counters = CounterValues::default();
        for (address, value) in [
            (0x3b0, u64::MAX),
            (0x3a0, 0x1f),
            (0x180, (8 << 60) | 1),
            (0x305, 0x100),
            (0x304, 2),
            (0x344, u64::from(interrupt_pending) << 1),
            (0x300, 1 << 11),
        ] {
            registers[1] = value;
            let change = machine
                .prepare(0, address << 20 | 0x9073, &registers, counters)
                .unwrap()
                .unwrap();
            machine.apply(change.effect, counters);
        }
        let mret = machine
            .prepare(0, 0x30200073, &registers, counters)
            .unwrap()
            .unwrap();
        machine.apply(mret.effect, counters);
        machine
    }

    #[test]
    fn interrupt_redirect_discards_a_late_instruction_pte_without_issuing_an_ad_write() {
        let mut arch = ArchState::new(0x4000, 0);
        arch.machine = Some(supervisor(true));
        let mut cpu = FiveStageCore::new(
            arch,
            crate::clock::CpuClock::new(crate::clock::Tick(1)).unwrap(),
        );
        let prediction = cpu.predictor.lookup(0x4000);
        let mut actions = Vec::new();
        cpu.start_fetch(0, 0x4000, prediction, crate::clock::Tick(1), &mut actions);
        let [
            SourceAction::Send {
                id,
                operation: Operation::PageTableRead,
                ..
            },
        ] = actions.as_slice()
        else {
            panic!()
        };
        let pending = *id;
        cpu.on_event(1, SourceEvent::Wake);
        assert_eq!(cpu.arch.pc, 0x100);
        let late = cpu.on_event(
            2,
            SourceEvent::Response(crate::memory::Response {
                source: 0,
                id: pending,
                result: ResponseResult::ReadData(0x0bu64.to_le_bytes().to_vec().into()),
            }),
        );
        assert!(
            late.iter()
                .all(|action| !matches!(action, SourceAction::Send { .. }))
        );
        assert_eq!(cpu.cpu_counters(2).unwrap()["ptw_stale"], 1);
        assert_eq!(cpu.arch.machine.as_ref().unwrap().snapshot().mepc, 0x4000);
    }

    fn stop_during_translation(
        five: bool,
        stop: u64,
        block_at: Option<u64>,
        bank_bytes: usize,
        root_pte: u64,
    ) -> (crate::memory::RunResult, crate::memory::Counters) {
        use crate::memory::{Route, RunLimits, StopReason, System, Target};

        struct Exit(u64);

        impl Source for Exit {
            fn on_event(&mut self, at: u64, event: SourceEvent) -> Vec<SourceAction> {
                match event {
                    SourceEvent::Wake if at == self.0 => vec![SourceAction::Exit(0)],
                    SourceEvent::Wake => vec![
                        SourceAction::Send {
                            at,
                            id: 0,
                            address: PhysicalAddress(if at == 0 { 0 } else { 8 }),
                            operation: Operation::Read { size: 8 },
                        },
                        SourceAction::WakeAt(self.0),
                    ],
                    SourceEvent::Response(_) => vec![],
                }
            }
        }

        let mut arch = ArchState::new(0x4000, 0x4000_0000);
        arch.machine = Some(supervisor(false));
        let clock = crate::clock::CpuClock::new(crate::clock::Tick(1)).unwrap();
        let mut cpu: Box<dyn CoreModel> = if five {
            Box::new(FiveStageCore::new(arch, clock))
        } else {
            Box::new(BlockingCore::from_arch(arch, clock))
        };
        let mut system = System::new(vec![0, 1]).unwrap();
        system
            .mount(Route {
                base: 0,
                target: Target::BankedRam {
                    size_bytes: 32768,
                    bank_bytes,
                    latency: 10,
                },
            })
            .unwrap();
        system.load_ram(0x1000, &root_pte.to_le_bytes()).unwrap();
        system.load_ram(0x1008, &0xcf_u64.to_le_bytes()).unwrap();
        system
            .load_ram(0x4000, &0x00013083_u32.to_le_bytes())
            .unwrap();
        system.add_cpu_source(0, 1, cpu.as_mut()).unwrap();
        system
            .add_source(1, block_at.unwrap_or(stop), Exit(stop))
            .unwrap();
        let result = system
            .run(RunLimits {
                events: 500,
                ticks: 1000,
            })
            .unwrap();
        assert_eq!(result.stop, StopReason::Exit(0));
        assert_eq!(result.measurement_end, stop);
        assert!(result.drain_complete && result.tick > stop);
        assert_eq!(cpu.report().committed, 0);
        let counts = cpu.cpu_counters(result.tick).unwrap();
        (result, counts)
    }

    #[test]
    fn external_stop_drains_instruction_and_data_walks_without_resuming_them() {
        for five in [false, true] {
            for (stop, block_at, leaves) in [
                (5, None, 0),
                (5, Some(0), 0),
                (26, None, 1),
                (26, Some(19), 1),
            ] {
                let (result, counts) = stop_during_translation(five, stop, block_at, 8, 0xcf);
                let reads: Vec<_> = result
                    .transactions
                    .iter()
                    .filter(|tx| matches!(tx.request.operation, Operation::PageTableRead))
                    .collect();
                assert_eq!(reads.len() as u64, leaves + 1);
                assert_eq!(reads.last().unwrap().withdrawn_at, block_at.map(|_| stop));
                assert_eq!(counts["ptw_started"], leaves + 1);
                assert_eq!(counts["ptw_stale"], 1);
                let elapsed: u64 = reads
                    .iter()
                    .map(|tx| tx.delivered_at.or(tx.withdrawn_at).unwrap() - tx.arrived_at)
                    .sum();
                assert_eq!(counts["ptw_ticks"], elapsed);
                assert_eq!(counts["ptw_1g_leaves"], leaves);
                assert_eq!(counts["discarded_fetches"], u64::from(five || leaves == 0));
            }
        }
    }

    #[test]
    fn external_stop_withdraws_data_walk_behind_same_bank_fetch() {
        let (result, counts) = stop_during_translation(true, 26, None, 64, 0xcf);
        assert!(
            result
                .transactions
                .iter()
                .any(|tx| tx.request.address.0 == 0x1008 && tx.withdrawn_at == Some(26))
        );
        assert_eq!(counts["ptw_ticks"], 12);
        assert_eq!(counts["ptw_stale"], 1);
        assert_eq!(counts["ptw_1g_leaves"], 1);
        assert_eq!(counts["discarded_fetches"], 1);
    }

    #[test]
    fn stop_after_translation_discards_the_outstanding_fetch_once() {
        for five in [false, true] {
            for block_at in [None, Some(10)] {
                let (result, counts) = stop_during_translation(five, 15, block_at, 64, 0xcf);
                let fetch = result
                    .transactions
                    .iter()
                    .find(|tx| matches!(tx.request.operation, Operation::Fetch { .. }))
                    .unwrap();
                if block_at.is_some() {
                    assert_eq!(fetch.withdrawn_at, Some(result.measurement_end));
                    assert_eq!(fetch.accepted_at, None);
                } else {
                    assert!(fetch.accepted_at.unwrap() < result.measurement_end);
                    assert!(fetch.delivered_at.unwrap() > result.measurement_end);
                }
                assert_eq!(counts["ptw_stale"], 0);
                assert_eq!(counts["ptw_1g_leaves"], 1);
                assert_eq!(
                    counts["discarded_fetches"], 1,
                    "five={five} block_at={block_at:?}"
                );
            }
        }
    }

    #[test]
    fn accepted_accessed_bit_update_completes_without_installing_a_translation_after_stop() {
        for five in [false, true] {
            let (result, counts) = stop_during_translation(five, 15, None, 8, 0x0f);
            let update = result
                .transactions
                .iter()
                .find(|tx| matches!(tx.request.operation, Operation::CompareExchange { .. }))
                .unwrap();
            assert!(update.accepted_at.unwrap() < result.measurement_end);
            assert!(update.delivered_at.unwrap() > result.measurement_end);
            assert_eq!(counts["ptw_ad_updates"], 1);
            assert_eq!(counts["ptw_stale"], 1);
            assert_eq!(counts["ptw_1g_leaves"], 0);
            assert_eq!(counts["ptw_ticks"], 20);
            assert_eq!(counts["discarded_fetches"], 1);
        }
    }

    #[test]
    fn translated_store_forwarding_reaches_the_dependent_branch() {
        use crate::memory::{Route, RunLimits, System, Target, access::PortAccess, fabric};
        for (suspend_idle, mem_load_bypass) in
            [(false, true), (true, true), (false, false), (true, false)]
        {
            let mut arch = ArchState::new(0x4000, 0).with_boot_arguments(0, 0, 6);
            arch.machine = Some(supervisor(false));
            arch.registers[10] = 0x8000;
            arch.registers[15] = 1;
            let data = Target::BankedRam {
                size_bytes: 4096,
                bank_bytes: 64,
                latency: 60,
            };
            let mut network = fabric::Network::default();
            network.entries.insert(0, fabric::Receiver::Target(0x8000));
            let access = PortAccess::compile(
                0,
                &network,
                &Default::default(),
                &[(0x8000, (0x8000..0x9000, data.kind().access_policy()))]
                    .into_iter()
                    .collect(),
            );
            let mut cpu = FiveStageCore::configured(
                arch,
                crate::clock::CpuClock::new(crate::clock::Tick(1)).unwrap(),
                PipelineConfig {
                    fetch_depth: 4.try_into().unwrap(),
                    store_capacity: 4,
                    suspend_idle,
                    mem_load_bypass,
                    ..Default::default()
                },
            )
            .with_access(std::sync::Arc::new(access));
            let mut system = System::new(vec![0]).unwrap();
            system
                .mount(Route {
                    base: 0,
                    target: Target::BankedRam {
                        size_bytes: 32768,
                        bank_bytes: 64,
                        latency: 1,
                    },
                })
                .unwrap();
            system
                .mount(Route {
                    base: 0x8000,
                    target: data,
                })
                .unwrap();
            system.load_ram(0x1000, &0xcf_u64.to_le_bytes()).unwrap();
            let program: [u32; 7] = [
                0x0005_3283,
                0x0005_3023,
                0x0005_3783,
                0x0007_8463,
                0x0010_0393,
                0x02a0_0313,
                0x0000_006f,
            ];
            let bytes: Vec<_> = program.into_iter().flat_map(u32::to_le_bytes).collect();
            system.load_ram(0x4000, &bytes).unwrap();
            system.add_cpu_source(0, 0, &mut cpu).unwrap();
            let result = system
                .run(RunLimits {
                    events: 10000,
                    ticks: 10000,
                })
                .unwrap();
            assert!(cpu.arch.instruction_limit);
            assert!(result.drain_complete);
            assert_eq!(cpu.arch.registers[15], 0);
            assert_eq!(
                cpu.arch.registers[7], 0,
                "dependent branch used the old register"
            );
            assert_eq!(cpu.arch.registers[6], 42);
            let c = cpu.cpu_counters(result.tick).unwrap();
            assert_eq!(c["pipeline.store_forwarded"], 1);
            assert_eq!(
                c["pipeline.load_ready_blocked"],
                u64::from(!mem_load_bypass)
            );
            assert_eq!(
                c["pipeline.bypass.mem_load.branch_rs1"],
                u64::from(mem_load_bypass)
            );
            assert_eq!(
                c["pipeline.bypass.wb_load.branch_rs1"],
                u64::from(!mem_load_bypass)
            );
        }
    }

    #[test]
    fn translated_lr_and_sc_on_different_virtual_aliases_share_the_physical_reservation() {
        use crate::memory::{Route, RunLimits, System, Target};
        let mut arch = ArchState::new(0x1000, 0x5000).with_boot_arguments(0, 0, 3);
        arch.machine = Some(supervisor(false));
        arch.registers[1] = 0x4000;
        arch.registers[4] = 77;
        let mut cpu = FiveStageCore::new(
            arch,
            crate::clock::CpuClock::new(crate::clock::Tick(1)).unwrap(),
        );
        let mut system = System::new(vec![0]).unwrap();
        system
            .mount(Route {
                base: 0,
                target: Target::BankedRam {
                    size_bytes: 32768,
                    bank_bytes: 64,
                    latency: 4,
                },
            })
            .unwrap();
        for (address, pte) in [
            (0x1000, 2u64 << 10 | 1),
            (0x2000, 3 << 10 | 1),
            (0x3008, 4 << 10 | 0x4b),
            (0x3020, 6 << 10 | 0xc7),
            (0x3028, 6 << 10 | 0xc7),
        ] {
            system.load_ram(address, &pte.to_le_bytes()).unwrap();
        }
        let program: [u32; 3] = [0x1000_b1af, 0x1841_32af, 0x0000_b303];
        let bytes = program
            .into_iter()
            .flat_map(u32::to_le_bytes)
            .collect::<Vec<_>>();
        system.load_ram(0x4000, &bytes).unwrap();
        system.add_cpu_source(0, 0, &mut cpu).unwrap();
        let result = system
            .run(RunLimits {
                events: 10000,
                ticks: 10000,
            })
            .unwrap();
        assert!(cpu.arch.instruction_limit);
        assert_eq!(
            (
                cpu.arch.registers[3],
                cpu.arch.registers[5],
                cpu.arch.registers[6]
            ),
            (0, 0, 77)
        );
        assert_eq!(
            result.layers["transactions"]["store_conditional_success"],
            1
        );
    }
}
