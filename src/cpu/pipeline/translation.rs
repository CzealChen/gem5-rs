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
            let result = self.arch.fetch_translation(pc, at);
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
                self.frontend.complete(token, true, |_| unreachable!());
                self.timing.discarded_fetches += 1;
                continue;
            }
            if at >= ready {
                let result = self.arch.fetch_translation(pc, at);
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
                self.frontend.complete(token, true, |_| unreachable!());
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
        actions: &mut Vec<SourceAction>,
    ) -> Mem {
        if at < ready {
            return Mem::Lookup(pending, ready);
        }
        let translation = self.arch.data_translation(&pending, at);
        self.finish_data_lookup(at, pending, translation, actions)
    }

    fn finish_data_lookup(
        &mut self,
        at: u64,
        pending: Pending,
        translation: Translation,
        actions: &mut Vec<SourceAction>,
    ) -> Mem {
        match translation {
            Translation::Physical(pa) => self.issue_memory(at, pending, pa, actions),
            Translation::Walk(walk, pa, op) => {
                let id = self.requests.next_id;
                actions.push(self.requests.send(at, pa, op));
                Mem::Walk(id, walk, pending)
            }
            Translation::Fault(fault) => Mem::Ready(ResultSlot::Fault(isa_fault(fault, None))),
            Translation::Busy | Translation::Stale => Mem::Lookup(pending, at),
        }
    }

    pub(super) fn translation_response(
        &mut self,
        at: u64,
        r: &crate::memory::Response,
        actions: &mut Vec<SourceAction>,
    ) -> bool {
        if let Some((token, walk)) = self.fetch_translations.walks.remove(&r.id) {
            let machine = self.arch.machine.as_mut().unwrap();
            let translation = if self.stopped || !self.frontend.live(token) {
                machine.cancel_walk(walk, Some(&r.result), at);
                Translation::Stale
            } else {
                machine.resume_walk(walk, &r.result, at)
            };
            self.finish_fetch_lookup(at, token, translation, actions);
            return true;
        }
        if matches!(self.memory, Some(Mem::Walk(id, ..)) if id == r.id) {
            let Some(Mem::Walk(_, walk, pending)) = self.memory.take() else {
                unreachable!()
            };
            let translation = self
                .arch
                .machine
                .as_mut()
                .unwrap()
                .resume_walk(walk, &r.result, at);
            self.memory = Some(self.finish_data_lookup(at, pending, translation, actions));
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
            cpu.execute = Some((
                0x4000,
                cpu.predictor.lookup(0x4000),
                Ok(Decoded::new(0x00013083)),
            ));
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
        cpu.reset_fetch(0x5000);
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
        assert_eq!(cpu.cpu_counters(2)["ptw_stale"], 1);
        assert_eq!(cpu.arch.machine.as_ref().unwrap().snapshot().mepc, 0x4000);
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
            let c = cpu.cpu_counters(result.tick);
            assert_eq!(c["pipeline.store_forwarded"], 1);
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
