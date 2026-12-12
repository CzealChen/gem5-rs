use super::*;
use crate::{
    address::PhysicalAddress,
    clock::Tick,
    cpu::{ArchState, BlockingCore, CoreModel, FiveStageCore},
    memory::{
        FixedTarget, MemoryMount, Route, RunLimits, Source, SourceAction, SourceEvent, StopReason,
        System, Target,
    },
};

struct Doorbell(Option<u64>);

#[test]
fn plic_arbitrates_equal_priorities_by_source_id_and_claims_below_threshold() {
    let mut plic = plic::Plic::new(95);
    for (id, priority) in [(1, 3), (33, 4), (65, 4)] {
        plic.access(id * 4, Some(priority));
        plic.access(0x2000 + id / 32 * 4, Some(1 << (id % 32)));
        plic.input(id as u32, true);
        plic.input(id as u32, false);
    }
    assert_eq!(plic.interrupts(), 1 << 11);
    plic.access(0x20_0000, Some(7));
    assert_eq!(plic.interrupts(), 0);
    for id in [33, 65, 1, 0] {
        assert_eq!(plic.access(0x20_0004, None), id);
    }
}

impl Source for Doorbell {
    fn on_event(&mut self, _: u64, _: SourceEvent) -> Vec<SourceAction> {
        self.0
            .take()
            .map(|at| SourceAction::Send {
                at,
                id: 0,
                address: crate::address::PhysicalAddress(0x10000),
                operation: Operation::Write {
                    data: 1u32.to_le_bytes().to_vec(),
                },
            })
            .into_iter()
            .collect()
    }
}

#[test]
fn wfi_resumes_on_locally_enabled_interrupt_even_with_global_interrupts_masked() {
    for five in [false, true] {
        for (doorbell, budget) in [(None, None), (Some(200), None), (None, Some(3))] {
            let platform = Platform::new(
                ClockConfig::Simulated {
                    tick_period: NonZeroU64::MIN,
                },
                10,
                95,
                NonZeroU64::MIN,
                NonZeroU64::MIN,
                vec![],
                vec![],
            )
            .unwrap();
            platform.timer().borrow_mut().compare = 10_000;
            let mut arch = ArchState::new(0, 4096);
            if let Some(budget) = budget {
                arch = arch.with_boot_arguments(0, 0, budget);
            }
            arch.machine = Some(Default::default());
            arch.timer = Some(platform.timer());
            let mut core: Box<dyn CoreModel> = if five {
                Box::new(FiveStageCore::new(
                    arch,
                    crate::clock::CpuClock::new(crate::clock::Tick(1)).unwrap(),
                ))
            } else {
                Box::new(BlockingCore::from_arch(
                    arch,
                    crate::clock::CpuClock::new(crate::clock::Tick(1)).unwrap(),
                ))
            };
            let console = RefCell::default();
            let mut bus = System::new(vec![0, 1]).unwrap();
            bus.set_request_window(0, std::num::NonZeroUsize::new(2).unwrap())
                .unwrap();
            bus.mount(Route {
                base: 0,
                target: Target::FixedRam {
                    size_bytes: 4096,
                    latency: 1,
                    capacity: 4,
                    bandwidth: None,
                    issue_interval: Tick(0),
                },
            })
            .unwrap();
            bus.mount(Route {
                base: 0x2000,
                target: Target::ExitMmio {
                    width: 8,
                    latency: 1,
                },
            })
            .unwrap();
            bus.mount(MemoryMount::device(
                PhysicalAddress(0x10000),
                65536,
                FixedTarget::new(
                    &[1],
                    platform.target(Kind::Clint, NonZeroU64::MIN, &console),
                )
                .unwrap(),
            ))
            .unwrap();
            let words = [
                0x08800193_u32,
                0x3041a073,
                0x10500073,
                0xc01023f3,
                0x00002137,
                0x00013023,
            ];
            bus.load_ram(
                0,
                &words
                    .iter()
                    .flat_map(|w| w.to_le_bytes())
                    .collect::<Vec<_>>(),
            )
            .unwrap();
            bus.add_cpu_source(0, 0, core.as_mut()).unwrap();
            bus.add_source(1, 0, Doorbell(doorbell)).unwrap();
            let result = bus
                .run(RunLimits {
                    events: 300,
                    ticks: 20000,
                })
                .unwrap();
            if budget.is_some() {
                assert!(core.report().instruction_limit, "five={five}");
                assert_eq!(core.report().committed, 3);
                assert!(
                    result.tick < 200,
                    "budget hit at WFI, stopped at {}, five={five}",
                    result.tick
                );
                continue;
            }
            assert_eq!(
                result.stop,
                StopReason::Exit(0),
                "five={five} doorbell={doorbell:?}"
            );
            let wake = doorbell.map_or(10000, |tick| tick + 1);
            let read = core.report().commits.iter().find(|c| c.pc == 12).unwrap();
            assert!(
                (wake..wake + 30).contains(&read.at),
                "five={five}, expected wake={wake}, read at {}",
                read.at
            );
            assert_eq!(core.report().committed, 6);
        }
    }
}
