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
use serde_json::json;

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

#[test]
fn plic_restore_rejects_impossible_state() {
    let mut plic = plic::Plic::new(95);
    plic.access(4, Some(3));
    plic.access(0x2000, Some(1 << 1));
    plic.input(1, true);
    let saved = serde_json::to_value(&plic).unwrap();
    for (path, value) in [
        ("/priority/0", json!(1)),
        ("/priority/1", json!(8)),
        ("/threshold/0", json!(8)),
        ("/pending/0", json!(1)),
        ("/level/0", json!(1)),
        ("/enable/0/0", json!(1)),
        ("/active/0", json!(2)),
    ] {
        let mut altered = saved.clone();
        *altered.pointer_mut(path).unwrap() = value;
        let state: plic::Plic = serde_json::from_value(altered).unwrap();
        assert!(plic::Plic::new(95).restore(state).is_err(), "{path}");
    }
    let narrow = plic::Plic::new(33);
    let mut altered = serde_json::to_value(&narrow).unwrap();
    *altered.pointer_mut("/enable/0/1").unwrap() = json!(4);
    let state: plic::Plic = serde_json::from_value(altered).unwrap();
    assert!(plic::Plic::new(33).restore(state).is_err());
}

#[test]
fn plic_completion_clears_active_when_source_is_disabled() {
    let mut plic = plic::Plic::new(95);
    plic.access(4, Some(1));
    plic.access(0x2000, Some(1 << 1));
    plic.input(1, true);
    assert_eq!(plic.access(0x20_0004, None), 1);
    assert_eq!(plic.interrupts(), 0);
    plic.access(0x2000, Some(0));
    plic.access(0x20_0004, Some(1));
    plic.access(0x2000, Some(1 << 1));
    plic.input(1, true);
    assert_eq!(plic.interrupts(), 1 << 11);
    assert_eq!(plic.access(0x20_0004, None), 1);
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

#[derive(Clone, Copy)]
struct WfiCase {
    five: bool,
    doorbell: Option<u64>,
    budget: Option<u64>,
    period: u64,
    timer_period: u64,
    compare: u64,
}

impl WfiCase {
    fn run(
        self,
        words: &[u32],
        deadlines: &[u64],
    ) -> (Box<dyn CoreModel>, crate::memory::RunResult) {
        let Self {
            five,
            doorbell,
            budget,
            period,
            timer_period,
            compare,
        } = self;
        let platform = Platform::new(
            ClockConfig::Simulated {
                tick_period: NonZeroU64::new(timer_period).unwrap(),
            },
            10,
            95,
            NonZeroU64::MIN,
            NonZeroU64::MIN,
            vec![],
            vec![],
        )
        .unwrap();
        platform.timer().borrow_mut().compare = compare;
        let mut arch = ArchState::new(0, 4096);
        if let Some(budget) = budget {
            arch = arch.with_boot_arguments(0, 0, budget);
        }
        arch.machine = Some(Default::default());
        arch.timer = Some(platform.timer());
        let cycle = crate::clock::CpuClock::new(Tick(period)).unwrap();
        let mut core: Box<dyn CoreModel> = if five {
            Box::new(FiveStageCore::new(arch, cycle))
        } else {
            Box::new(BlockingCore::from_arch(arch, cycle))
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
        let limit = |ticks| RunLimits { events: 300, ticks };
        let mut pauses = deadlines.windows(2);
        let result = bus
            .run_with_pauses(limit(deadlines[0]), |_, tick| {
                Ok(pauses.next().map(|pair| {
                    assert_eq!(tick, Tick(pair[0]));
                    limit(pair[1])
                }))
            })
            .unwrap();
        assert!(pauses.next().is_none());
        (core, result)
    }
}

#[test]
fn wfi_resumes_on_locally_enabled_interrupt_even_with_global_interrupts_masked() {
    for five in [false, true] {
        for (doorbell, budget, ticks, period, timer_period, compare) in [
            (None, None, 20000, 1, 1, 10_000),
            (Some(200), None, 20000, 1, 1, 10_000),
            (None, Some(3), 20000, 1, 1, 10_000),
            (None, None, 9998, 3, 1, 10_000),
            (None, None, 20000, 3, 1, 10_000),
            (None, None, 9998, 3, 2, u64::MAX),
            (None, None, 9998, 2, 1, u64::MAX),
            (Some(200), None, 20000, 1, 2, u64::MAX),
        ] {
            let words = [
                0x08800193_u32,
                0x3041a073,
                0x10500073,
                0xc01023f3,
                0x00002137,
                0x00013023,
            ];
            let (core, result) = WfiCase {
                five,
                doorbell,
                budget,
                period,
                timer_period,
                compare,
            }
            .run(&words, &[ticks]);
            if ticks < compare && doorbell.is_none() {
                assert_eq!(result.stop, StopReason::TickLimit);
                assert_eq!(core.report().committed, 3);
                let counts = &result.layers["cpu/cpu"];
                assert_eq!(counts["wfi_wakeups"], 0);
                assert_eq!(
                    counts["wfi_wait_ticks"],
                    ticks - core.report().commits[2].at
                );
                if five {
                    assert_eq!(counts["pipeline.edges"], ticks / period + 1);
                }
                continue;
            }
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
            let wake = doorbell.map_or(compare, |tick| tick + 1);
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

#[test]
fn wfi_samples_software_and_timer_priority_at_the_cpu_edge() {
    let mut words = vec![
        0x04000193, 0x30519073, 0x08800193, 0x30419073, 0x30046073, 0x10500073, 0x00002137,
        0x00013023,
    ];
    words.resize(16, 0);
    words.extend([
        0x34202273, 0x00f27213, 0x341022f3, 0x00100313, 0x00431333, 0x30433073, 0x30200073,
    ]);
    for five in [false, true] {
        for (arrival, causes) in [(304, [3, 7]), (305, [7, 3])] {
            let case = WfiCase {
                five,
                doorbell: Some(arrival - 1),
                budget: None,
                period: 4,
                timer_period: 1,
                compare: 301,
            };
            let (cpu, result) = case.run(&words, &[1000]);
            assert_eq!(result.stop, StopReason::Exit(0));
            let doorbell = result
                .transactions
                .iter()
                .find(|t| t.request.source == 1)
                .unwrap();
            assert_eq!(doorbell.completed_at, Some(arrival));
            let report = cpu.report();
            let writes = |pc| {
                report
                    .commits
                    .iter()
                    .filter(|c| c.pc == pc)
                    .map(|c| c.writeback.unwrap().value)
                    .collect::<Vec<_>>()
            };
            assert_eq!(
                writes(64),
                causes.map(|cause| (1 << 63) | cause),
                "five={five} arrival={arrival}"
            );
            assert_eq!(writes(72), [24, 24]);
            assert_eq!(report.timer_interrupts, 1);
            assert_eq!(report.commits.iter().filter(|c| c.pc == 24).count(), 1);
            let counters = &result.layers["cpu/cpu"];
            assert_eq!(counters["wfi_wakeups"], 1);
            assert_eq!(counters["wfi_wait_ticks"], 304 - report.commits[5].at);
            let (resumed, segmented) = case.run(&words, &[300, 301, 303, 304, 305, 1000]);
            assert_eq!(segmented, result);
            assert_eq!(resumed.report().commits, report.commits);
        }
    }
}

#[test]
fn checkpoint_restores_platform_lines_and_uart_in_flight() {
    let platform = || {
        Platform::new(
            ClockConfig::Simulated {
                tick_period: NonZeroU64::MIN,
            },
            3,
            95,
            NonZeroU64::new(1_000_000).unwrap(),
            NonZeroU64::new(1_000_000).unwrap(),
            vec![66],
            vec![65],
        )
        .unwrap()
    };
    let original = platform();
    let restored = platform();
    let output = RefCell::new(vec![Byte { at: 0, value: 64 }]);
    let resumed = RefCell::default();
    {
        let mut s = original.signals.borrow_mut();
        s.plic.access(12, Some(3));
        s.plic.access(0x2000, Some(8));
        s.uart.access(0, 3, Some(3));
        s.uart.access(0, 1, Some(1));
        s.uart.access(0, 0, Some(65));
        s.msip = true;
        s.refresh();
    }
    original.timer.borrow_mut().compare = 400;
    original.timer.borrow_mut().set_time(0, 12);
    for kind in [Kind::Clint, Kind::Plic, Kind::Uart, Kind::Finisher] {
        let data = serde_json::to_vec(
            &original
                .target(kind, NonZeroU64::MIN, &output)
                .save_device()
                .unwrap(),
        )
        .unwrap();
        restored
            .target(kind, NonZeroU64::MIN, &resumed)
            .restore_device(serde_json::from_slice(&data).unwrap())
            .unwrap();
    }
    for at in [1, 160, 320, 388] {
        assert_eq!(
            original.timer.borrow().interrupts(at),
            restored.timer.borrow().interrupts(at)
        );
    }
    assert_eq!(
        restored.timer.borrow().interrupts(388),
        (1 << 3) | (1 << 7) | (1 << 11)
    );
    original.flush_console(400, &output).unwrap();
    restored.flush_console(400, &resumed).unwrap();
    assert_eq!(output, resumed);
    assert_eq!(resumed.borrow().len(), 2);
    assert_eq!(restored.signals.borrow_mut().plic.access(0x200004, None), 3);
    assert_eq!(restored.signals.borrow_mut().uart.access(400, 0, None), 66);
    let (_, rx) = std::sync::mpsc::channel();
    restored.attach_serial(rx, Box::new(std::io::sink()));
    assert!(
        restored
            .target(Kind::Uart, NonZeroU64::MIN, &resumed)
            .save_device()
            .is_err()
    );
}
