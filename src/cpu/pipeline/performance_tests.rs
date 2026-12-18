use super::tests::drive;
use super::*;

#[test]
fn partial_store_lookup_retries_count_each_waiting_edge_once() {
    for cycles in [0, 1, 3, 12] {
        let cpu = FiveStageCore::configured(
            ArchState::new(0, 256),
            crate::clock::CpuClock::new(crate::clock::Tick(1)).unwrap(),
            PipelineConfig {
                store_capacity: 4,
                store_lookup_cycles: cycles,
                ..Default::default()
            },
        )
        .with_access(ram_access(256..272));
        let mut previous = 0;
        let (cpu, _) = super::tests::drive_core(
            cpu,
            &[0x000100a3, 0x00013183, 0],
            ResponseResult::ReadData(99u64.to_le_bytes().to_vec().into()),
            |_| 1,
            |cpu| {
                let current =
                    cpu.cpu_counters(cpu.last_event).unwrap()["pipeline.store_partial_wait_cycles"];
                assert!(
                    current - previous <= 1,
                    "more than one sample at {}",
                    cpu.last_event
                );
                previous = current;
            },
        );
        assert_eq!(cpu.arch.registers[3], 99);
        assert!(previous > 0);
    }
}

#[test]
fn store_lookup_latency_delays_forwarding_and_dependent_execution() {
    for cycles in [0, 1, 3, 12] {
        let cpu = FiveStageCore::configured(
            ArchState::new(0, 256),
            crate::clock::CpuClock::new(crate::clock::Tick(1)).unwrap(),
            PipelineConfig {
                store_capacity: 4,
                store_lookup_cycles: cycles,
                ..Default::default()
            },
        )
        .with_access(ram_access(256..272));
        let (cpu, requests) = super::tests::drive_core(
            cpu,
            &[0x00213023, 0x00013183, 0x00118213, 0],
            ResponseResult::ReadData(99u64.to_le_bytes().to_vec().into()),
            |_| 1,
            |_| {},
        );
        assert_eq!(cpu.arch.registers[3], 256);
        assert_eq!(cpu.arch.registers[4], 257);
        let delay = u64::from(cycles).max(1);
        assert_eq!(cpu.arch.commits[1].at, 5 + delay);
        assert_eq!(cpu.arch.commits[2].at, 6 + delay);
        assert!(
            !requests
                .iter()
                .any(|(_, _, op)| matches!(op, Operation::Read { .. }))
        );
        let counts = cpu.cpu_counters(cpu.last_event).unwrap();
        assert_eq!(counts["pipeline.store_lookup_started"], 1);
        assert_eq!(
            counts["pipeline.store_lookup_wait_cycles"],
            u64::from(cycles)
        );
        assert_eq!(counts["pipeline.load_dependency_wait"], u64::from(cycles));
    }
}

#[test]
fn nonoverlapping_load_waits_for_store_lookup_before_accessing_memory() {
    for cycles in [0, 1, 3, 12] {
        let cpu = FiveStageCore::configured(
            ArchState::new(0, 256),
            crate::clock::CpuClock::new(crate::clock::Tick(1)).unwrap(),
            PipelineConfig {
                store_capacity: 4,
                store_lookup_cycles: cycles,
                ..Default::default()
            },
        )
        .with_access(ram_access(256..272));
        let (cpu, requests) = super::tests::drive_core(
            cpu,
            &[0x00213023, 0x00813183, 0],
            ResponseResult::ReadData(99u64.to_le_bytes().to_vec().into()),
            |_| 1,
            |_| {},
        );
        let reads: Vec<_> = requests
            .iter()
            .filter(|(_, _, op)| matches!(op, Operation::Read { .. }))
            .collect();
        assert_eq!(reads.len(), 1);
        assert_eq!(reads[0].0, 4 + u64::from(cycles));
        assert_eq!(reads[0].1, 264);
        assert_eq!(cpu.arch.registers[3], 99);
        assert_eq!(
            cpu.cpu_counters(cpu.last_event).unwrap()["pipeline.store_forwarded"],
            0
        );
    }
}

#[test]
fn integer_units_occupy_execute_for_their_own_latency() {
    for (alu, multiply, divide) in [(1, 1, 1), (1, 3, 9), (3, 2, 6)] {
        let config = PipelineConfig {
            alu_cycles: alu.try_into().unwrap(),
            multiply_cycles: multiply.try_into().unwrap(),
            divide_cycles: divide.try_into().unwrap(),
            ..Default::default()
        };
        let cpu = FiveStageCore::configured(
            ArchState::new(0, 256),
            crate::clock::CpuClock::new(crate::clock::Tick(1)).unwrap(),
            config,
        );
        let (cpu, _) = super::tests::drive_core(
            cpu,
            &[
                0x00600093, 0x02108133, 0x021141b3, 0x00318233, 0x000012b7, 0x00001317, 0,
            ],
            ResponseResult::WriteAck,
            |_| 1,
            |_| {},
        );
        assert_eq!(cpu.arch.registers[2], 36);
        assert_eq!(cpu.arch.registers[3], 6);
        assert_eq!(cpu.arch.registers[4], 12);
        let commits = &cpu.arch.commits;
        assert_eq!(commits[1].at - commits[0].at, multiply as u64);
        assert_eq!(commits[2].at - commits[1].at, divide as u64);
        assert_eq!(commits[0].at, 4 + alu as u64);
        assert_eq!(commits.len(), 6);
        assert!(
            commits[2..]
                .windows(2)
                .all(|pair| pair[1].at - pair[0].at == alu as u64)
        );
        assert_eq!(cpu.arch.registers[5], 4096);
        assert_eq!(cpu.arch.registers[6], 4096 + 20);
        assert_eq!(
            cpu.cpu_counters(cpu.last_event).unwrap()["arithmetic_stall_ticks"],
            (4 * alu + multiply + divide - 6) as u64
        );
    }
}

#[test]
fn steady_streams_retire_each_cycle_without_false_dependencies() {
    for (word, expected) in [(0x00108093, 127), (0x00100093, 0), (0x00100013, 0)] {
        let mut words = vec![word; 128];
        words.push(0);
        let (cpu, _) = drive(&words, u64::MAX, ResponseResult::WriteAck);
        let commits = cpu.report().commits;
        assert_eq!(commits.len(), 128);
        assert!(commits.windows(2).all(|c| c[1].at - c[0].at == 1));
        let c = cpu.cpu_counters(cpu.last_event).unwrap();
        assert_eq!(c["pipeline.commit_gap.1"], 127);
        assert_eq!(c["pipeline.bypass.mem_alu.alu_rs1"], expected);
        for stage in ["if", "id", "ex", "mem", "wb"] {
            let n = |field| c[&format!("pipeline.stage.{stage}.{field}")];
            assert_eq!(n("valid") + n("idle"), c["pipeline.edges"]);
            assert_eq!(
                n("valid"),
                n("advanced") + n("blocked") + n("waiting") + n("flushed")
            );
        }
    }
}

#[test]
fn load_forwarding_distinguishes_store_operands_and_memory_wait() {
    for (word, role) in [(0x00313023, "store_data"), (0x0001b023, "store_address")] {
        let (cpu, _) = drive(
            &[0x00013183, word, 0],
            u64::MAX,
            ResponseResult::ReadData(256u64.to_le_bytes().to_vec().into()),
        );
        let c = cpu.cpu_counters(cpu.last_event).unwrap();
        assert_eq!(c[&format!("pipeline.bypass.mem_load.{role}")], 1);
        assert_eq!(c["pipeline.load_dependency_wait"], 6);
        assert_eq!(c["pipeline.load_ready_blocked"], 0);
        assert_eq!(c["pipeline.stage.ex.blocked"], 13);
        assert_eq!(c["pipeline.load_completed"], 1);
        assert_eq!(c["pipeline.load_completion_ticks"], 7);
        assert_eq!(c["pipeline.load_completion.5_8"], 1);
    }
}

#[test]
fn recovery_histogram_ends_at_first_correct_path_retirement() {
    let (cpu, _) = drive(
        &[0x00000463, 0x00100093, 0x00200113, 0],
        u64::MAX,
        ResponseResult::WriteAck,
    );
    let c = cpu.cpu_counters(cpu.last_event).unwrap();
    assert_eq!(c["pipeline.conditional_branches"], 1);
    assert_eq!(c["pipeline.conditional_redirects"], 1);
    assert_eq!(c["pipeline.recovery.3"], 1);
    assert_eq!(c["pipeline.recovery_cycles"], 3);
    assert_eq!(
        cpu.report()
            .commits
            .iter()
            .map(|c| c.at)
            .collect::<Vec<_>>(),
        [5, 6]
    );
}

#[test]
fn independent_registers_and_wb_register_file_path() {
    let words: Vec<_> = (0..128)
        .map(|i| if i % 2 == 0 { 0x00108093 } else { 0x00110113 })
        .chain([0])
        .collect();
    let (cpu, _) = drive(&words, u64::MAX, ResponseResult::WriteAck);
    let c = cpu.cpu_counters(cpu.last_event).unwrap();
    assert_eq!(c["pipeline.commit_gap.1"], 127);
    assert_eq!(c["pipeline.bypass.mem_alu.alu_rs1"], 0);
    assert_eq!(c["pipeline.bypass.wb_alu.alu_rs1"], 126);
    assert_eq!(cpu.arch.registers[1], 64);
    assert_eq!(cpu.arch.registers[2], 320);
}

#[test]
fn branch_patterns_and_consecutive_recoveries() {
    for pattern in 0..3 {
        let mut words = Vec::new();
        for i in 0..16 {
            let taken = pattern == 0 || (pattern == 2 && i % 2 == 0);
            words.extend([if taken { 0x00000463 } else { 0x00001463 }, 0x00108093]);
        }
        words.extend([0x00110113, 0]);
        let (cpu, _) = drive(&words, u64::MAX, ResponseResult::WriteAck);
        let c = cpu.cpu_counters(cpu.last_event).unwrap();
        let expected = [16, 0, 8][pattern];
        assert_eq!(c["pipeline.conditional_branches"], 16);
        assert_eq!(c["pipeline.conditional_redirects"], expected);
        assert_eq!(c["pipeline.recovery_started"], expected);
        assert_eq!(c["pipeline.recovery_completed"], expected);
        assert_eq!(
            c["pipeline.recovery.3"] + c["pipeline.recovery.4"] + c["pipeline.recovery.5_8"],
            expected
        );
        assert_eq!(cpu.arch.registers[1], 16 - expected);
    }
}

#[test]
fn jal_jalr_and_branch_consumers_are_distinct() {
    let (cpu, _) = drive(
        &[
            0x0080006f, 0, 0x01400093, 0x00008067, 0, 0x00008463, 0x00100113, 0,
        ],
        u64::MAX,
        ResponseResult::WriteAck,
    );
    let c = cpu.cpu_counters(cpu.last_event).unwrap();
    assert_eq!(c["pipeline.jal"], 1);
    assert_eq!(c["pipeline.jalr"], 1);
    assert_eq!(c["pipeline.conditional_branches"], 1);
    assert_eq!(c["pipeline.conditional_redirects"], 0);
    assert_eq!(c["pipeline.bypass.mem_alu.jalr_target"], 1);
    let (cpu, _) = drive(
        &[0x00100093, 0x00108463, 0, 0x00100113, 0],
        u64::MAX,
        ResponseResult::WriteAck,
    );
    let c = cpu.cpu_counters(cpu.last_event).unwrap();
    assert_eq!(c["pipeline.bypass.mem_alu.branch_rs1"], 1);
    assert_eq!(c["pipeline.bypass.mem_alu.branch_rs2"], 1);
}

#[test]
fn late_fetch_recovery_latency_and_unfinished_recovery() {
    let (cpu, _) = super::tests::drive_with_fetch_latency(
        &[0x00000463, 0, 0x00100113, 0],
        u64::MAX,
        ResponseResult::WriteAck,
        |address| if address == 8 { 12 } else { 1 },
    );
    let c = cpu.cpu_counters(cpu.last_event).unwrap();
    assert_eq!(c["pipeline.recovery.9_16"], 1);
    assert_eq!(c["pipeline.recovery_cycles"], 14);
    assert_eq!(c["pipeline.recovery_completed"], 1);
    let (cpu, _) = drive(&[0x00000463, 0, 0], u64::MAX, ResponseResult::WriteAck);
    let c = cpu.cpu_counters(cpu.last_event).unwrap();
    assert_eq!(c["pipeline.recovery_started"], 1);
    assert_eq!(c["pipeline.recovery_completed"], 0);
}

#[test]
fn trap_handler_retirement_cannot_complete_an_interrupted_branch_recovery() {
    use crate::clock::{CpuClock, Tick};
    use std::{cell::RefCell, num::NonZeroU64, rc::Rc};

    for interrupt in [true, false] {
        let mut words = [0x13; 20];
        words[..6].copy_from_slice(&[
            0x04000093, 0x30509073, 0x08000093, 0x3040a073, 0x30046073, 0x00000463,
        ]);
        if !interrupt {
            words[7] = 0x00000073;
        }
        words[16] = 0x341022f3;
        words[17] = 0x00000463;
        words[19] = 0x342023f3;
        let mut arch = ArchState::new(0, 256).with_boot_arguments(0, 0, 9);
        arch.machine = Some(Default::default());
        let timer = Rc::new(RefCell::new(crate::timer::Timer::new(NonZeroU64::MIN)));
        arch.timer = Some(timer.clone());
        let cpu = FiveStageCore::new(arch, CpuClock::new(Tick(1)).unwrap());
        let mut interrupted_stalls = Vec::new();
        let (cpu, _) = super::tests::drive_core(
            cpu,
            &words,
            ResponseResult::WriteAck,
            |pc| if interrupt && pc == 28 { 12 } else { 1 },
            |cpu| {
                if interrupt && cpu.report().commits.last().is_some_and(|c| c.pc == 20) {
                    if cpu.report().timer_interrupts == 0 {
                        timer.borrow_mut().compare = cpu.last_event;
                    } else {
                        interrupted_stalls
                            .push(cpu.cpu_counters(cpu.last_event).unwrap()["control_stall_ticks"]);
                    }
                }
            },
        );
        if interrupt {
            assert!(interrupted_stalls.len() >= 2);
            assert_eq!(interrupted_stalls.first(), interrupted_stalls.last());
        }
        assert_eq!(cpu.arch.registers[5], 28);
        assert_eq!(
            cpu.arch.registers[7],
            if interrupt { (1 << 63) | 7 } else { 11 }
        );
        let counts = cpu.cpu_counters(cpu.last_event).unwrap();
        assert_eq!(counts["pipeline.recovery_started"], 2);
        assert_eq!(counts["pipeline.recovery_completed"], 1);
        assert_eq!(counts["pipeline.recovery.4"], 1);
        assert_eq!(counts["pipeline.recovery_cycles"], 4);
    }
}

#[test]
fn roi_markers_snapshot_before_younger_execute_activity() {
    let mut boundaries = Vec::new();
    super::tests::drive_observed(
        &[
            0x00100513,
            crate::m5::Operation::WorkBegin.instruction(),
            0x00000463,
            0,
            0x00100193,
            0x00100513,
            crate::m5::Operation::WorkEnd.instruction(),
            0x0080006f,
            0,
            0x00100213,
            0,
        ],
        u64::MAX,
        ResponseResult::WriteAck,
        |_| 1,
        |cpu| {
            if let Some(boundary) = cpu.take_roi_boundary() {
                assert_eq!(boundary.1["pipeline.edges"], cpu.last_event);
                boundaries.push(boundary);
            }
        },
    );
    assert_eq!(boundaries.len(), 2);
    assert!(boundaries[0].0 && !boundaries[1].0);
    let delta = |key: &str| boundaries[1].1[key] - boundaries[0].1[key];
    assert_eq!(delta("branches"), 1);
    assert_eq!(delta("pipeline.conditional_branches"), 1);
    assert_eq!(delta("pipeline.jal"), 0);
    assert_eq!(delta("pipeline.recovery_started"), 1);
}

#[test]
fn wb_load_path_and_load_to_x0_do_not_create_false_bypasses() {
    let (cpu, _) = drive(
        &[0x00013183, 0x00100093, 0x00118233, 0],
        u64::MAX,
        ResponseResult::ReadData(41u64.to_le_bytes().to_vec().into()),
    );
    let c = cpu.cpu_counters(cpu.last_event).unwrap();
    assert_eq!(cpu.arch.registers[4], 42);
    assert_eq!(c["pipeline.bypass.wb_load.alu_rs1"], 1);
    assert_eq!(c["pipeline.bypass.mem_alu.alu_rs2"], 1);
    let (cpu, _) = drive(
        &[0x00013003, 0x00100093, 0],
        u64::MAX,
        ResponseResult::ReadData(41u64.to_le_bytes().to_vec().into()),
    );
    let c = cpu.cpu_counters(cpu.last_event).unwrap();
    assert_eq!(cpu.arch.registers[0], 0);
    assert_eq!(cpu.arch.registers[1], 1);
    assert_eq!(c["pipeline.load_dependency_wait"], 0);
    assert_eq!(c["pipeline.bypass.mem_load.alu_rs1"], 0);
}

#[test]
fn changing_indirect_targets_and_sequential_taken_branch() {
    let (cpu, _) = drive(
        &[
            0x01000093, 0x00008067, 0, 0, 0x02000093, 0x00008067, 0, 0, 0x00100113, 0,
        ],
        u64::MAX,
        ResponseResult::WriteAck,
    );
    let c = cpu.cpu_counters(cpu.last_event).unwrap();
    assert_eq!(c["pipeline.jalr"], 2);
    assert_eq!(c["pipeline.recovery_completed"], 2);
    assert_eq!(
        cpu.report()
            .commits
            .iter()
            .map(|c| c.pc)
            .collect::<Vec<_>>(),
        [0, 4, 16, 20, 32]
    );
    let (cpu, _) = drive(
        &[0x00000263, 0x00100113, 0],
        u64::MAX,
        ResponseResult::WriteAck,
    );
    let c = cpu.cpu_counters(cpu.last_event).unwrap();
    assert_eq!(c["pipeline.conditional_branches"], 1);
    assert_eq!(c["pipeline.conditional_redirects"], 0);
    assert_eq!(c["pipeline.commit_gap.1"], 1);
}

#[test]
fn newest_writer_supplies_both_store_operands_after_load_wait() {
    let (cpu, requests) = drive(
        &[0x00800193, 0x00013183, 0x0031b023, 0],
        u64::MAX,
        ResponseResult::ReadData(64u64.to_le_bytes().to_vec().into()),
    );
    let writes: Vec<_> = requests
        .iter()
        .filter_map(|(at, addr, op)| match op {
            Operation::Write { data } => Some((*at, *addr, data.as_slice())),
            _ => None,
        })
        .collect();
    assert_eq!(writes, [(11, 64, 64u64.to_le_bytes().as_slice())]);
    let c = cpu.cpu_counters(cpu.last_event).unwrap();
    for role in ["store_address", "store_data"] {
        assert_eq!(c[&format!("pipeline.bypass.mem_load.{role}")], 1);
    }
}

#[test]
fn illegal_load_encoding_does_not_consume_an_address_operand() {
    let (cpu, _) = drive(
        &[0x00013183, 0x0001f103],
        u64::MAX,
        ResponseResult::ReadData(64u64.to_le_bytes().to_vec().into()),
    );
    assert_eq!(cpu.report().fault.unwrap().pc, 4);
    assert_eq!(
        cpu.cpu_counters(cpu.last_event).unwrap()["pipeline.load_dependency_wait"],
        0
    );
}

#[test]
fn branch_chooses_mem_over_same_register_wb_and_flushes_younger_writer() {
    let (cpu, _) = drive(
        &[
            0x00000093, 0x00100093, 0x00009463, 0x00700093, 0x00008213, 0,
        ],
        u64::MAX,
        ResponseResult::WriteAck,
    );
    assert_eq!(
        cpu.report()
            .commits
            .iter()
            .map(|c| (c.at, c.pc))
            .collect::<Vec<_>>(),
        [(5, 0), (6, 4), (7, 8), (10, 16)]
    );
    assert_eq!(cpu.arch.registers[4], 1);
    let counters = cpu.cpu_counters(cpu.last_event).unwrap();
    assert_eq!(counters["pipeline.bypass.mem_alu.branch_rs1"], 1);
    assert_eq!(counters["pipeline.bypass.wb_alu.branch_rs1"], 0);
}

#[test]
fn idle_fetch_observes_timer_interrupt_before_memory_responds() {
    use crate::clock::{CpuClock, Tick};
    use crate::memory::{Route, RunLimits, StopReason, System, Target};
    use std::{cell::RefCell, num::NonZeroU64, rc::Rc};

    for suspend_idle in [false, true] {
        let mut arch = ArchState::new(0, 4096);
        arch.machine = Some(Default::default());
        let mut timer = crate::timer::Timer::new(NonZeroU64::MIN);
        timer.compare = 70;
        arch.timer = Some(Rc::new(RefCell::new(timer)));
        let mut cpu = FiveStageCore::configured(
            arch,
            CpuClock::new(Tick(1)).unwrap(),
            PipelineConfig {
                suspend_idle,
                ..Default::default()
            },
        );
        let mut bus = System::new(vec![0]).unwrap();
        bus.mount(Route {
            base: 0,
            target: Target::FixedRam {
                size_bytes: 4096,
                latency: 20,
                capacity: 1,
                bandwidth: None,
                issue_interval: Tick(0),
            },
        })
        .unwrap();
        let program = [0x08000093_u32, 0x3040a073, 0x30046073, 0x13];
        bus.load_ram(
            0,
            &program
                .into_iter()
                .flat_map(u32::to_le_bytes)
                .collect::<Vec<_>>(),
        )
        .unwrap();
        bus.add_cpu_source(0, 0, &mut cpu).unwrap();
        let run = bus
            .run(RunLimits {
                events: 500,
                ticks: 70,
            })
            .unwrap();
        assert_eq!(run.stop, StopReason::TickLimit);
        assert_eq!(cpu.report().committed, 3);
        assert_eq!(
            cpu.report().timer_interrupts,
            1,
            "suspend_idle={suspend_idle}"
        );
    }
}

#[test]
fn sleeping_fetch_snapshot_checks_inclusive_edge_count_without_mutating_state() {
    for period in [1, 2] {
        let mut cpu = FiveStageCore::configured(
            ArchState::new(0, 256),
            crate::clock::CpuClock::new(crate::clock::Tick(period)).unwrap(),
            PipelineConfig {
                suspend_idle: true,
                ..Default::default()
            },
        );
        cpu.on_event(0, SourceEvent::Wake);
        let snapshot = cpu.cpu_counters(u64::MAX);
        if period == 1 {
            assert_eq!(snapshot.unwrap_err(), "pipeline edge count overflow");
        } else {
            assert_eq!(snapshot.unwrap()["pipeline.edges"], 1 << 63);
        }
        assert_eq!(cpu.cpu_counters(0).unwrap()["pipeline.edges"], 1);
    }
}

#[test]
fn sleeping_fetch_wakes_on_delivery_edge_and_accounts_for_skipped_cycles() {
    let config = PipelineConfig {
        suspend_idle: true,
        ..Default::default()
    };
    let mut cpu = FiveStageCore::configured(
        ArchState::new(0, 256),
        crate::clock::CpuClock::new(crate::clock::Tick(2)).unwrap(),
        config,
    );
    let actions = cpu.on_event(0, SourceEvent::Wake);
    assert!(!actions.iter().any(|a| matches!(a, SourceAction::WakeAt(_))));
    assert_eq!(cpu.cpu_counters(8).unwrap()["pipeline.edges"], 5);
    let wake = cpu.on_event(
        10,
        SourceEvent::Response(crate::memory::Response {
            id: 0,
            source: 0,
            result: ResponseResult::ReadData(19u32.to_le_bytes().to_vec().into()),
        }),
    );
    assert_eq!(wake, [SourceAction::WakeAt(10)]);
    cpu.on_event(10, SourceEvent::Wake);
    let counters = cpu.cpu_counters(10).unwrap();
    assert_eq!(counters["pipeline.edges"], 6);
    assert_eq!(counters["fetch_stall_ticks"], 10);
}

#[test]
fn buffered_failure_during_drain_keeps_measurement_reason_and_store_address() {
    use crate::memory::{
        Fault as TargetFault, Request, Route, RunLimits, StopReason, System, Target,
        TargetCompletion,
    };
    use std::num::{NonZeroU64, NonZeroUsize};

    struct Contender;
    impl Source for Contender {
        fn on_event(&mut self, at: u64, event: SourceEvent) -> Vec<SourceAction> {
            if matches!(event, SourceEvent::Wake) {
                vec![SourceAction::Send {
                    at,
                    id: 0,
                    address: crate::address::PhysicalAddress(256),
                    operation: Operation::Read { size: 8 },
                }]
            } else {
                Vec::new()
            }
        }
    }

    struct RejectCompletion;
    impl crate::memory::FixedDevice for RejectCompletion {
        fn select_lane(&self, _: usize, _: &Request) -> Result<usize, TargetFault> {
            Ok(0)
        }
        fn service_latency(&self, _: crate::clock::Tick, _: usize, _: &Request) -> NonZeroU64 {
            NonZeroU64::new(20).unwrap()
        }
        fn complete(&mut self, _: crate::clock::Tick, _: usize, _: &Request) -> TargetCompletion {
            TargetCompletion::Respond(ResponseResult::Fault(TargetFault::Unmapped))
        }
    }

    for budget in [1, 2] {
        let experiment = crate::experiment::Experiment::new(crate::experiment::Config {
            tick_femtoseconds: 1,
            instruction_budget: budget,
        })
        .unwrap();
        let mut cpu = FiveStageCore::configured(
            ArchState::new(0, 256).with_experiment(experiment),
            crate::clock::CpuClock::new(crate::clock::Tick(1)).unwrap(),
            PipelineConfig {
                store_capacity: 1,
                ..Default::default()
            },
        );
        cpu = cpu.with_access(ram_access(256..264));
        let mut system = System::new(vec![0, 1]).unwrap();
        system.add_source(1, 0, Contender).unwrap();
        system
            .mount(Route {
                base: 0,
                target: Target::FixedRam {
                    size_bytes: 128,
                    latency: 1,
                    capacity: 4,
                    issue_interval: crate::clock::Tick(0),
                    bandwidth: None,
                },
            })
            .unwrap();
        system
            .mount(crate::memory::MemoryMount::device(
                crate::address::PhysicalAddress(256),
                8,
                crate::memory::FixedTarget::new(&[1], RejectCompletion).unwrap(),
            ))
            .unwrap();
        let program = [0x00213023u32, 0x13, 0];
        system
            .load_ram(
                0,
                &program
                    .into_iter()
                    .flat_map(u32::to_le_bytes)
                    .collect::<Vec<_>>(),
            )
            .unwrap();
        system
            .set_request_window(0, NonZeroUsize::new(4).unwrap())
            .unwrap();
        system.add_cpu_source(0, 0, &mut cpu).unwrap();
        let result = system
            .run(RunLimits {
                events: 1000,
                ticks: 1000,
            })
            .unwrap();
        assert!(matches!(result.stop, StopReason::SourceStopped { .. }));
        assert_eq!(cpu.report().committed, budget);
        assert!(cpu.report().instruction_limit);
        assert_eq!(cpu.buffered_byte(257), Some(1));
        assert_eq!(result.outstanding, 1);
        assert!(!result.drain_complete);
        if budget == 2 {
            let failure = result.failure.unwrap();
            assert_eq!(
                (failure.component.as_str(), failure.address),
                ("cpu_store_buffer", 256)
            );
            assert!(result.tick > result.measurement_end);
            assert!(result.stats.retries > 0);
            assert!(
                result
                    .transactions
                    .iter()
                    .any(|tx| tx.request.id == failure.id
                        && tx.request.address == crate::address::PhysicalAddress(256))
            );
        } else {
            assert!(result.failure.is_none());
        }
    }
}

#[test]
fn fetch_request_credits_and_instruction_slots_are_independent() {
    let cpu = FiveStageCore::configured(
        ArchState::new(0, 256),
        crate::clock::CpuClock::new(crate::clock::Tick(1)).unwrap(),
        PipelineConfig {
            fetch_depth: std::num::NonZeroUsize::new(4).unwrap(),
            fetch_buffer_entries: std::num::NonZeroUsize::new(1),
            ..Default::default()
        },
    );
    let (cpu, requests) = super::tests::drive_core(
        cpu,
        &[0x13, 0x13, 0x13, 0],
        ResponseResult::WriteAck,
        |_| 3,
        |_| {},
    );
    assert_eq!(requests[1].0 - requests[0].0, 3);
    assert_eq!(cpu.report().committed, 3);
    let counts = cpu.cpu_counters(cpu.last_event).unwrap();
    assert!(counts["pipeline.fetch_buffer_full_cycles"] > 0);
    assert_eq!(counts["pipeline.fetch_request_full_cycles"], 0);
    for name in [
        "fetch_requests",
        "fetch_slots",
        "fetch_stale",
        "commit_slots",
    ] {
        assert_eq!(
            counts
                .iter()
                .filter(|(k, _)| k.starts_with(&format!("pipeline.{name}.")))
                .map(|(_, v)| v)
                .sum::<u64>(),
            counts["pipeline.edges"]
        );
    }
}

#[test]
fn buffered_store_allows_independent_execution_and_forwards_before_retirement() {
    for (next, expected) in [(0x00100193, 1), (0x00013183, 256)] {
        let cpu = FiveStageCore::configured(
            ArchState::new(0, 256),
            crate::clock::CpuClock::new(crate::clock::Tick(1)).unwrap(),
            PipelineConfig {
                store_capacity: 4,
                ..Default::default()
            },
        )
        .with_access(ram_access(256..272));
        let (cpu, requests) = super::tests::drive_core(
            cpu,
            &[0x00213023, next, 0],
            ResponseResult::ReadData(0u64.to_le_bytes().to_vec().into()),
            |_| 1,
            |_| {},
        );
        assert_eq!(cpu.arch.registers[3], expected);
        assert_eq!(
            cpu.report()
                .commits
                .iter()
                .map(|c| c.at)
                .collect::<Vec<_>>(),
            [5, 6]
        );
        assert!(
            !requests
                .iter()
                .any(|(_, _, op)| matches!(op, Operation::Read { .. }))
        );
    }
}

#[test]
fn pending_store_shadows_full_fifo_before_the_younger_load_executes() {
    let cpu = FiveStageCore::configured(
        ArchState::new(0, 256),
        crate::clock::CpuClock::new(crate::clock::Tick(1)).unwrap(),
        PipelineConfig {
            store_capacity: 1,
            ..Default::default()
        },
    )
    .with_access(ram_access(256..272));
    let (cpu, requests) = super::tests::drive_core(
        cpu,
        &[0x00213023, 0x00013023, 0x00013183, 0],
        ResponseResult::ReadData(99u64.to_le_bytes().to_vec().into()),
        |_| 1,
        |_| {},
    );
    assert_eq!(cpu.arch.registers[3], 0);
    assert_eq!(cpu.report().commits.len(), 3);
    assert!(
        !requests
            .iter()
            .any(|(_, _, operation)| matches!(operation, Operation::Read { .. }))
    );
    let counts = cpu.cpu_counters(cpu.last_event).unwrap();
    assert!(counts["pipeline.store_full_cycles"] > 0);
    assert_eq!(counts["pipeline.store_pending_forwarded"], 1);
}

#[test]
fn atomics_wait_for_buffered_stores_and_count_ordering_wait() {
    for (word, kind) in [
        (0x100132af, crate::memory::AtomicKind::LoadReserved),
        (0x181132af, crate::memory::AtomicKind::StoreConditional),
        (0x001132af, crate::memory::AtomicKind::Add),
    ] {
        let cpu = FiveStageCore::configured(
            ArchState::new(0, 256),
            crate::clock::CpuClock::new(crate::clock::Tick(1)).unwrap(),
            PipelineConfig {
                store_capacity: 4,
                ..Default::default()
            },
        )
        .with_access(ram_access(256..272));
        let (cpu, requests) = super::tests::drive_core(
            cpu,
            &[0x00213023, word, 0],
            ResponseResult::ReadData(0u64.to_le_bytes().to_vec().into()),
            |_| 1,
            |_| {},
        );
        let write_at = requests
            .iter()
            .find(|(_, _, operation)| matches!(operation, Operation::Write { .. }))
            .expect("buffered store write")
            .0;
        let atomic_at = requests
            .iter()
            .find(|(_, _, operation)| {
                matches!(operation, Operation::Atomic { kind: actual, .. } if *actual == kind)
            })
            .expect("atomic request")
            .0;
        assert!(
            atomic_at >= write_at + 7,
            "{kind:?} issued at {atomic_at} after {write_at}"
        );
        let counts = cpu.cpu_counters(cpu.last_event).unwrap();
        assert!(counts["pipeline.store_order_wait_cycles"] > 0, "{kind:?}");
    }
}

#[test]
fn store_capacity_and_fence_order_retirement_after_full_fifo() {
    let mut observations = Vec::new();
    let words = [0x00213023, 0x00013423, 0x0000000f, 0x00013183, 0];
    let mut cpu = FiveStageCore::configured(
        ArchState::new(0, 256),
        crate::clock::CpuClock::new(crate::clock::Tick(1)).unwrap(),
        PipelineConfig {
            store_capacity: 1,
            ..Default::default()
        },
    );
    cpu = cpu.with_access(ram_access(256..272));
    let (cpu, requests) = super::tests::drive_core(
        cpu,
        &words,
        ResponseResult::ReadData(256u64.to_le_bytes().to_vec().into()),
        |_| 1,
        |cpu| observations.push(cpu.stores.len()),
    );
    assert!(cpu.cpu_counters(cpu.last_event).unwrap()["pipeline.store_full_cycles"] > 0);
    assert_eq!(observations.into_iter().max(), Some(1));
    let commits = cpu.report().commits;
    let writes: Vec<_> = requests
        .iter()
        .filter(|(_, _, op)| matches!(op, Operation::Write { .. }))
        .collect();
    assert_eq!(writes.len(), 2);
    assert_eq!(commits[0].at, writes[0].0);
    assert!(commits[1].at >= writes[0].0 + 7);
    assert!(commits[2].at >= writes[1].0 + 7);
    assert_eq!(cpu.arch.registers[3], 256);
}

#[test]
fn stale_taken_prediction_cannot_skip_the_successor_of_a_non_branch() {
    for word in [
        0x00013183,
        0x00213023,
        0x340021f3,
        crate::m5::Operation::Rpns.instruction(),
        0x13,
    ] {
        let experiment = crate::experiment::Experiment::new(crate::experiment::Config {
            tick_femtoseconds: 1000,
            instruction_budget: 2,
        })
        .unwrap();
        let mut arch = ArchState::new(0, 256).with_experiment(experiment);
        arch.machine = Some(Default::default());
        let mut cpu = FiveStageCore::configured(
            arch,
            crate::clock::CpuClock::new(crate::clock::Tick(1)).unwrap(),
            PipelineConfig {
                btb_entries: 4,
                ..Default::default()
            },
        );
        cpu.predictor.train(
            0,
            true,
            8,
            false,
            cpu.predictor.lookup(0),
            riscv::ReturnStackAction::None,
        );
        let (cpu, _) = super::tests::drive_core(
            cpu,
            &[word, 0x00100213, 0x00200213],
            ResponseResult::ReadData(42u64.to_le_bytes().to_vec().into()),
            |_| 1,
            |_| {},
        );
        assert_eq!(cpu.arch.registers[4], 1, "{word:#x}");
        let counters = cpu.cpu_counters(cpu.last_event).unwrap();
        assert_eq!(counters["pipeline.predictions"], 0);
        assert_eq!(counters["pipeline.recovery_completed"], 1);
    }
}

#[test]
fn predictor_latency_and_issue_interval_are_independent() {
    for (latency, interval, first, spacing) in
        [(0, 1, 5, 1), (2, 1, 7, 1), (0, 3, 5, 3), (2, 2, 7, 2)]
    {
        let config = PipelineConfig {
            fetch_depth: std::num::NonZeroUsize::new(4).unwrap(),
            btb_entries: 8,
            lookup_cycles: latency,
            lookup_interval: std::num::NonZeroU32::new(interval).unwrap(),

            ..Default::default()
        };
        let cpu = FiveStageCore::configured(
            ArchState::new(0, 256),
            crate::clock::CpuClock::new(crate::clock::Tick(1)).unwrap(),
            config,
        );
        let (cpu, requests) = super::tests::drive_core(
            cpu,
            &[0x13, 0x13, 0x13, 0],
            ResponseResult::WriteAck,
            |_| 1,
            |_| {},
        );
        let commits = cpu.report().commits;
        assert_eq!(commits.len(), 3);
        assert_eq!(commits[0].at, first);
        assert_eq!(requests[1].0 - requests[0].0, spacing);
        assert_eq!(commits[2].at - commits[0].at, 2 * spacing);
    }
}

#[test]
fn trained_targets_wait_for_feedback_but_redirects_cancel_it() {
    for (latency, interval, feedback, gap) in
        [(0, 1, 2, 3), (2, 1, 2, 5), (0, 4, 1, 4), (0, 1, 20, 21)]
    {
        let config = PipelineConfig {
            fetch_depth: std::num::NonZeroUsize::new(4).unwrap(),
            btb_entries: 8,
            lookup_cycles: latency,
            lookup_interval: std::num::NonZeroU32::new(interval).unwrap(),
            feedback_cycles: feedback,
            ..Default::default()
        };
        let cpu = FiveStageCore::configured(
            ArchState::new(0, 256),
            crate::clock::CpuClock::new(crate::clock::Tick(1)).unwrap(),
            config,
        );
        let (cpu, requests) = super::tests::drive_core(
            cpu,
            &[0x00800093, 0xfff08093, 0xfe009ee3, 0x13, 0],
            ResponseResult::WriteAck,
            |_| 1,
            |_| {},
        );
        let predicted: Vec<_> = requests
            .windows(2)
            .filter(|r| r[0].1 == 8 && r[1].1 == 4)
            .collect();
        assert!(predicted.len() >= 4);
        let counters = cpu.cpu_counters(cpu.last_event).unwrap();
        assert_eq!(
            counters["pipeline.fetch_interval_wait_cycles"] > 0,
            interval > 1
        );
        assert_eq!(
            counters["pipeline.fetch_target_wait_cycles"] > 0,
            gap > u64::from(interval)
        );
        for pair in predicted {
            assert_eq!(pair[1].0 - pair[0].0, gap);
        }
        assert!(
            requests
                .windows(2)
                .all(|r| r[1].0 - r[0].0 >= u64::from(interval))
        );
        let commits = cpu.report().commits;
        assert_eq!(commits.len(), 18);
        if feedback == 20 {
            assert_eq!(commits[17].at - commits[16].at, 3);
        }
    }
}

#[test]
fn a_single_fetch_slot_waits_for_the_prediction_before_reuse() {
    for latency in [0, 2] {
        let cpu = FiveStageCore::configured(
            ArchState::new(0, 256),
            crate::clock::CpuClock::new(crate::clock::Tick(1)).unwrap(),
            PipelineConfig {
                btb_entries: 8,
                lookup_cycles: latency,
                ..Default::default()
            },
        );
        let (cpu, requests) = super::tests::drive_core(
            cpu,
            &[0x00800093, 0xfff08093, 0xfe009ee3, 0],
            ResponseResult::WriteAck,
            |_| 1,
            |_| {},
        );
        let counters = cpu.cpu_counters(cpu.last_event).unwrap();
        assert_eq!(cpu.arch.registers[1], 0);
        assert_eq!(cpu.report().committed, 17);
        assert_eq!(counters["pipeline.predictions"], 8);
        assert_eq!(counters["pipeline.fetch_target_wait_cycles"], 0);
        assert!(counters["pipeline.btb_hits"] > 0);
        assert!(counters["redirects"] < 7);
        assert_eq!(requests[1].0 - requests[0].0, 1 + u64::from(latency));
    }
}

#[test]
fn ready_fetch_blocked_by_decode_is_not_waiting_for_a_younger_response() {
    let mut cpu = FiveStageCore::configured(
        ArchState::new(0, 256),
        crate::clock::CpuClock::new(crate::clock::Tick(1)).unwrap(),
        PipelineConfig {
            fetch_depth: std::num::NonZeroUsize::new(2).unwrap(),
            ..Default::default()
        },
    );
    for (id, pc) in [(0, 0), (1, 4)] {
        cpu.frontend.push(
            id,
            pc,
            cpu.predictor.lookup(pc),
            crate::clock::Tick(0),
            None,
        );
    }
    cpu.frontend.complete(0, false, |_| Ok(0x13));
    let state = cpu.stage_state(0);
    assert!(state.valid[0]);
    assert!(!state.waiting[0]);
}

fn ram_access(range: std::ops::Range<u64>) -> std::sync::Arc<crate::memory::access::PortAccess> {
    use crate::memory::{
        Target,
        access::PortAccess,
        fabric::{Network, Receiver},
    };
    let mut network = Network::default();
    network.entries.insert(0, Receiver::Target(range.start));
    let target = Target::FixedRam {
        size_bytes: (range.end - range.start) as usize,
        latency: 1,
        capacity: 1,
        issue_interval: crate::clock::Tick(0),
        bandwidth: None,
    };
    std::sync::Arc::new(PortAccess::compile(
        0,
        &network,
        &Default::default(),
        &[(range.start, (range, target.kind().access_policy()))]
            .into_iter()
            .collect(),
    ))
}

#[test]
fn a_load_to_branch_waits_for_the_newest_writer_and_squashes_the_fallthrough() {
    let (cpu, _) = drive(
        &[
            0x00100193, 0x00013183, 0x00018463, 0x00900213, 0x00300293, 0,
        ],
        u64::MAX,
        ResponseResult::ReadData(0u64.to_le_bytes().into()),
    );
    let counters = cpu.cpu_counters(cpu.last_event).unwrap();
    assert_eq!(counters["pipeline.bypass.mem_load.branch_rs1"], 1);
    assert_eq!(counters["pipeline.load_dependency_wait"], 6);
    assert_eq!(cpu.arch.registers[4], 0);
    assert_eq!(cpu.arch.registers[5], 3);
    assert!(!cpu.report().commits.iter().any(|c| c.pc == 12));
}

#[test]
fn early_branch_redirect_and_fence_handle_returned_words_before_prediction_finishes() {
    for first in [0x00000463u32, 0x0000100f] {
        for returned in [true, false] {
            let mut cpu = FiveStageCore::configured(
                ArchState::new(0, 256),
                crate::clock::CpuClock::new(crate::clock::Tick(1)).unwrap(),
                PipelineConfig {
                    lookup_cycles: 2,
                    lookup_interval: std::num::NonZeroU32::new(3).unwrap(),
                    fetch_depth: std::num::NonZeroUsize::new(2).unwrap(),
                    ..Default::default()
                },
            );
            for at in 0..=5 {
                for action in cpu.on_event(at, SourceEvent::Wake) {
                    if let SourceAction::Send { id, address, .. } = action {
                        let word = if address.0 == 0 {
                            first
                        } else if returned {
                            0x13
                        } else {
                            continue;
                        };
                        cpu.on_event(
                            at + 1,
                            SourceEvent::Response(crate::memory::Response {
                                source: 0,
                                id,
                                result: ResponseResult::ReadData(
                                    word.to_le_bytes().to_vec().into(),
                                ),
                            }),
                        );
                    }
                }
            }
            let c = cpu.cpu_counters(5).unwrap();
            let flushed = if first == 0x00000463 {
                0
            } else {
                u64::from(returned)
            };
            assert_eq!(c["pipeline.stage.if.flushed"], flushed);
            assert_eq!(c["discarded_fetches"], flushed);
        }
    }
}

#[test]
fn disabling_mem_load_bypass_interlocks_only_the_immediate_consumer() {
    for (load, consumer, depends, expected) in [
        (0x00013183, 0x00118213, true, 42),
        (0x00013183, 0x00100213, false, 1),
        (0x00013003, 0x00100213, false, 1),
    ] {
        for bypass in [true, false] {
            let config = PipelineConfig {
                mem_load_bypass: bypass,
                ..Default::default()
            };
            let cpu = FiveStageCore::configured(
                ArchState::new(0, 256),
                crate::clock::CpuClock::new(crate::clock::Tick(1)).unwrap(),
                config,
            );
            let (cpu, _) = super::tests::drive_core(
                cpu,
                &[load, consumer, 0],
                ResponseResult::ReadData(41u64.to_le_bytes().into()),
                |_| 1,
                |_| {},
            );
            let blocked = u64::from(depends && !bypass);
            let c = cpu.cpu_counters(cpu.last_event).unwrap();
            assert_eq!(cpu.arch.registers[4], expected);
            assert_eq!(cpu.arch.commits[1].at - cpu.arch.commits[0].at, 1 + blocked);
            assert_eq!(c["pipeline.load_ready_blocked"], blocked);
            assert_eq!(c["pipeline.load_dependency_wait"], 6 * u64::from(depends));
            assert_eq!(c["load_use_stall_ticks"], 7 * u64::from(depends) + blocked);
            assert_eq!(
                c["pipeline.bypass.mem_load.alu_rs1"],
                u64::from(depends && bypass)
            );
            assert_eq!(c["pipeline.bypass.wb_load.alu_rs1"], blocked);
        }
    }
}

#[test]
fn lookup_interval_masks_target_wait_only_until_the_port_is_free() {
    let mut cpu = FiveStageCore::configured(
        ArchState::new(0, 256),
        crate::clock::CpuClock::new(crate::clock::Tick(1)).unwrap(),
        PipelineConfig {
            fetch_depth: std::num::NonZeroUsize::new(2).unwrap(),
            btb_entries: 8,
            lookup_interval: std::num::NonZeroU32::new(2).unwrap(),
            feedback_cycles: 3,
            ..Default::default()
        },
    );
    cpu.predictor.train(
        0,
        true,
        16,
        false,
        cpu.predictor.lookup(0),
        riscv::ReturnStackAction::None,
    );
    for (at, interval, target) in [(0, 0, 0), (1, 1, 0), (2, 1, 1), (3, 1, 2), (4, 1, 2)] {
        cpu.on_event(at, SourceEvent::Wake);
        let counts = cpu.cpu_counters(at).unwrap();
        assert_eq!(counts["pipeline.fetch_interval_wait_cycles"], interval);
        assert_eq!(counts["pipeline.fetch_target_wait_cycles"], target);
    }
    assert_eq!(cpu.fetch_pc, 20);
}

#[test]
fn precise_traps_flush_younger_work_once_even_when_return_also_redirects() {
    for (instruction, epc, fault) in [
        (0x30046073, 24, false),
        (0x30200073, 0, false),
        (0x00000073, 20, true),
    ] {
        let mut words = [0x13; 20];
        words[..7].copy_from_slice(&[
            0x04000093,
            0x30509073,
            0x30001073,
            0x30416073,
            0x34416073,
            instruction,
            0x00100313,
        ]);
        words[16] = 0x341022f3;
        words[17] = 0x342023f3;
        let mut arch = ArchState::new(0, 256).with_boot_arguments(0, 0, 8);
        arch.machine = Some(Default::default());
        let cpu = FiveStageCore::new(
            arch,
            crate::clock::CpuClock::new(crate::clock::Tick(1)).unwrap(),
        );
        let mut handler = None;
        let (cpu, _) = super::tests::drive_core(
            cpu,
            &words,
            ResponseResult::WriteAck,
            |_| 1,
            |cpu| {
                if cpu
                    .report()
                    .commits
                    .last()
                    .is_some_and(|commit| commit.pc == 64)
                {
                    handler = Some(cpu.cpu_counters(cpu.last_event).unwrap());
                }
            },
        );
        assert_eq!(cpu.arch.registers[5], epc);
        assert_eq!(cpu.arch.registers[6], 0);
        assert_eq!(
            cpu.arch.registers[7],
            if fault { 11 } else { (1 << 63) | 1 }
        );
        let counters = handler.unwrap();
        for stage in ["if", "id", "ex"] {
            assert_eq!(
                counters[&format!("pipeline.stage.{stage}.flushed")],
                1,
                "{instruction:#x} {stage}"
            );
        }
        assert_eq!(counters["pipeline.stage.wb.flushed"], u64::from(fault));
        assert_eq!(counters["discarded_fetches"], 3);
    }
}

#[test]
fn stopped_fetch_releases_both_request_and_buffer_capacity() {
    for withdrawn in [true, false] {
        let mut cpu = FiveStageCore::new(
            ArchState::new(0, 256),
            crate::clock::CpuClock::new(crate::clock::Tick(1)).unwrap(),
        );
        let requests = cpu.on_event(0, SourceEvent::Wake);
        let id = requests
            .iter()
            .find_map(|action| match action {
                SourceAction::Send {
                    id,
                    operation: Operation::Fetch { .. },
                    ..
                } => Some(*id),
                _ => None,
            })
            .unwrap();
        cpu.on_stop();
        if withdrawn {
            cpu.on_withdraw(crate::clock::Tick(1), id);
        } else {
            let response = crate::memory::Response {
                source: 0,
                id,
                result: ResponseResult::Fault(crate::memory::Fault::Unmapped),
            };
            assert!(cpu.on_event(1, SourceEvent::Response(response)).is_empty());
        }
        assert_eq!(cpu.cpu_counters(1).unwrap()["discarded_fetches"], 1);
        assert!(cpu.frontend.has_capacity(1, 1));
    }
}

#[test]
fn branch_in_id_uses_forwarded_alu_result() {
    let (cpu, requests) = drive(
        &[
            0x00100093, 0x00000093, 0x00000463, 0x00100113, 0x00200193, 0,
        ],
        u64::MAX,
        ResponseResult::WriteAck,
    );
    let fetches: Vec<_> = requests
        .iter()
        .filter(|(_, _, op)| matches!(op, Operation::Fetch { .. }))
        .map(|(at, address, _)| (*at, *address))
        .collect();
    assert_eq!(&fetches[..4], &[(0, 0), (1, 4), (2, 8), (3, 16)]);
    assert_eq!(
        cpu.report()
            .commits
            .iter()
            .map(|commit| commit.pc)
            .collect::<Vec<_>>(),
        [0, 4, 8, 16]
    );
    assert_eq!(cpu.arch.registers[3], 2);
}

#[test]
fn branch_in_id_waits_for_the_execute_producer() {
    let (cpu, requests) = drive(
        &[
            0x00100093, 0x00009663, 0x00100113, 0x00200193, 0x00300193, 0,
        ],
        u64::MAX,
        ResponseResult::WriteAck,
    );
    let fetches: Vec<_> = requests
        .iter()
        .filter(|(_, _, op)| matches!(op, Operation::Fetch { .. }))
        .map(|(at, address, _)| (*at, *address))
        .collect();
    assert_eq!(&fetches[..5], &[(0, 0), (1, 4), (2, 8), (3, 12), (4, 16)]);
    assert_eq!(
        cpu.report()
            .commits
            .iter()
            .map(|commit| commit.pc)
            .collect::<Vec<_>>(),
        [0, 4, 16]
    );
    assert_eq!(cpu.arch.registers[3], 3);
    let c = cpu.cpu_counters(cpu.last_event).unwrap();
    assert_eq!(c["pipeline.conditional_redirects"], 1);
    assert_eq!(c["discarded_fetches"], 2);
}

#[test]
fn branch_in_id_uses_the_explicit_memory_completion_bypass() {
    for (bypass, target_at) in [(true, 7), (false, 8)] {
        let cpu = FiveStageCore::configured(
            ArchState::new(0, 256),
            crate::clock::CpuClock::new(crate::clock::Tick(1)).unwrap(),
            PipelineConfig {
                store_capacity: 4,
                store_lookup_cycles: 3,
                mem_load_bypass: bypass,
                ..Default::default()
            },
        )
        .with_access(ram_access(256..272));
        let (cpu, requests) = super::tests::drive_core(
            cpu,
            &[
                0x00213023, 0x00013183, 0x00000013, 0x00019663, 0x00100213, 0x00200293, 0x00300193,
                0,
            ],
            ResponseResult::WriteAck,
            |_| 1,
            |_| {},
        );
        let target: Vec<_> = requests
            .iter()
            .filter(|(_, address, op)| *address == 24 && matches!(op, Operation::Fetch { .. }))
            .map(|(at, _, _)| *at)
            .collect();
        assert_eq!(target.first(), Some(&target_at), "bypass={bypass}");
        assert_eq!(
            cpu.report()
                .commits
                .iter()
                .map(|commit| commit.pc)
                .collect::<Vec<_>>(),
            [0, 4, 8, 12, 24]
        );
        assert_eq!(cpu.arch.registers[3], 3);
        assert_eq!(cpu.arch.registers[4], 0);
        assert_eq!(cpu.arch.registers[5], 0);
    }
}

#[test]
fn branch_in_id_does_not_use_a_pending_service_result() {
    let experiment = crate::experiment::Experiment::new(crate::experiment::Config {
        tick_femtoseconds: 1000,
        instruction_budget: u64::MAX,
    })
    .unwrap();
    let mut arch = ArchState::new(0, 256).with_experiment(experiment);
    arch.registers[10] = 7;
    let cpu = FiveStageCore::new(
        arch,
        crate::clock::CpuClock::new(crate::clock::Tick(1)).unwrap(),
    );
    let (cpu, _) = super::tests::drive_core(
        cpu,
        &[
            crate::m5::Operation::Rpns.instruction(),
            0x00051663,
            0x00100093,
            0x00200113,
            0x00300193,
            0,
        ],
        ResponseResult::WriteAck,
        |_| 1,
        |_| {},
    );
    assert_eq!(
        cpu.report()
            .commits
            .iter()
            .map(|commit| commit.pc)
            .collect::<Vec<_>>(),
        [0, 4, 8, 12, 16]
    );
    assert_eq!(cpu.arch.registers[10], 0);
    assert_eq!(cpu.arch.registers[1], 1);
    assert_eq!(cpu.arch.registers[2], 2);
    assert_eq!(cpu.arch.registers[3], 3);
    let c = cpu.cpu_counters(cpu.last_event).unwrap();
    assert_eq!(c["pipeline.conditional_branches"], 1);
    assert_eq!(c["pipeline.conditional_redirects"], 0);
    assert_eq!(c["pipeline.recovery_started"], 0);
}

#[test]
fn branch_in_id_forwards_writeback_result_without_waiting_for_retirement() {
    let (cpu, requests) = drive(
        &[
            0x00100093, 0x00000013, 0x00000013, 0x00009663, 0x00100113, 0x00200193, 0x00300193, 0,
        ],
        u64::MAX,
        ResponseResult::WriteAck,
    );
    let fetches: Vec<_> = requests
        .iter()
        .filter(|(_, _, op)| matches!(op, Operation::Fetch { .. }))
        .map(|(at, address, _)| (*at, *address))
        .collect();
    assert_eq!(&fetches[..5], &[(0, 0), (1, 4), (2, 8), (3, 12), (4, 24)]);
    assert_eq!(
        cpu.report()
            .commits
            .iter()
            .map(|commit| commit.pc)
            .collect::<Vec<_>>(),
        [0, 4, 8, 12, 24]
    );
    assert_eq!(cpu.arch.registers[3], 3);
    let c = cpu.cpu_counters(cpu.last_event).unwrap();
    assert_eq!(c["pipeline.conditional_redirects"], 1);
    assert_eq!(c["pipeline.recovery.3"], 1);
}

#[test]
fn branch_in_id_respects_mem_load_bypass_for_load_operands() {
    for (bypass, target_at) in [(true, 10), (false, 11)] {
        let cpu = FiveStageCore::configured(
            ArchState::new(0, 256),
            crate::clock::CpuClock::new(crate::clock::Tick(1)).unwrap(),
            PipelineConfig {
                mem_load_bypass: bypass,
                ..Default::default()
            },
        );
        let (cpu, requests) = super::tests::drive_core(
            cpu,
            &[
                0x00013083, 0x00000013, 0x00009663, 0x00100113, 0x00200193, 0x00300193, 0,
            ],
            ResponseResult::ReadData(1u64.to_le_bytes().to_vec().into()),
            |_| 1,
            |_| {},
        );
        let target: Vec<_> = requests
            .iter()
            .filter(|(_, address, op)| *address == 20 && matches!(op, Operation::Fetch { .. }))
            .map(|(at, _, _)| *at)
            .collect();
        assert_eq!(target.first(), Some(&target_at), "bypass={bypass}");
        assert_eq!(cpu.arch.registers[3], 3);
    }
}

#[test]
fn branch_in_id_waits_for_an_older_unresolved_branch() {
    let (cpu, requests) = drive(
        &[
            0x00013083, 0x00009863, 0x00000463, 0x00100113, 0x1f400193, 0x0c800213, 0,
        ],
        u64::MAX,
        ResponseResult::ReadData(1u64.to_le_bytes().to_vec().into()),
    );
    assert!(
        !requests
            .iter()
            .any(|(_, address, op)| *address == 16 && matches!(op, Operation::Fetch { .. }))
    );
    assert_eq!(
        cpu.report()
            .commits
            .iter()
            .map(|commit| commit.pc)
            .collect::<Vec<_>>(),
        [0, 4, 20]
    );
    assert_eq!(cpu.arch.registers[3], 0);
    assert_eq!(cpu.arch.registers[4], 200);
    let c = cpu.cpu_counters(cpu.last_event).unwrap();
    assert_eq!(c["pipeline.conditional_branches"], 1);
    assert_eq!(c["pipeline.conditional_redirects"], 1);
}

#[test]
fn wfi_store_wait_idle_suspension_preserves_state_and_layers() {
    use crate::clock::{CpuClock, Tick};
    use crate::memory::{Route, RunLimits, StopReason, System, Target};
    use std::{cell::RefCell, num::NonZeroU64, rc::Rc};

    let program = [
        0x08000093u32,
        0x30409073,
        0x30046073,
        0x00113023,
        0x10500073,
        0x00200193,
        0x00000013,
    ];
    let mut baseline = None;
    for suspend_idle in [false, true] {
        let mut arch = ArchState::new(0, 512);
        arch.machine = Some(Default::default());
        let mut timer = crate::timer::Timer::new(NonZeroU64::MIN);
        timer.compare = 400;
        arch.timer = Some(Rc::new(RefCell::new(timer)));
        let mut cpu = FiveStageCore::configured(
            arch,
            CpuClock::new(Tick(1)).unwrap(),
            PipelineConfig {
                store_capacity: 1,
                suspend_idle,
                ..Default::default()
            },
        );
        let mut bus = System::new(vec![0]).unwrap();
        bus.mount(Route {
            base: 0,
            target: Target::FixedRam {
                size_bytes: 4096,
                latency: 30,
                capacity: 1,
                bandwidth: None,
                issue_interval: Tick(0),
            },
        })
        .unwrap();
        bus.load_ram(
            0,
            &program
                .into_iter()
                .flat_map(u32::to_le_bytes)
                .collect::<Vec<_>>(),
        )
        .unwrap();
        bus.add_cpu_source(0, 0, &mut cpu).unwrap();
        let run = bus
            .run(RunLimits {
                events: 5000,
                ticks: 250,
            })
            .unwrap();
        assert_eq!(run.stop, StopReason::TickLimit);
        assert_eq!(cpu.report().committed, 5);
        let commits: Vec<_> = cpu
            .report()
            .commits
            .iter()
            .map(|commit| (commit.at, commit.pc, commit.instruction))
            .collect();
        let observed = (run.tick, run.layers, commits);
        if let Some((baseline_tick, baseline_layers, baseline_commits, awake_events)) =
            baseline.as_ref()
        {
            assert_eq!(observed.0, *baseline_tick);
            assert_eq!(observed.1, *baseline_layers);
            assert_eq!(observed.2, *baseline_commits);
            assert!(run.events < *awake_events);
        } else {
            baseline = Some((observed.0, observed.1, observed.2, run.events));
        }
    }
}

#[test]
fn store_full_idle_suspension_preserves_state_and_layers() {
    use crate::clock::{CpuClock, Tick};
    use crate::memory::{Route, RunLimits, StopReason, System, Target};

    let program = [
        0x00100093u32,
        0x00113023,
        0x00113423,
        0x00113823,
        0x00000013,
    ];
    let mut baseline = None;
    for suspend_idle in [false, true] {
        let mut cpu = FiveStageCore::configured(
            ArchState::new(0, 512),
            CpuClock::new(Tick(1)).unwrap(),
            PipelineConfig {
                store_capacity: 1,
                suspend_idle,
                ..Default::default()
            },
        );
        let mut bus = System::new(vec![0]).unwrap();
        bus.mount(Route {
            base: 0,
            target: Target::FixedRam {
                size_bytes: 4096,
                latency: 30,
                capacity: 1,
                bandwidth: None,
                issue_interval: Tick(0),
            },
        })
        .unwrap();
        bus.load_ram(
            0,
            &program
                .into_iter()
                .flat_map(u32::to_le_bytes)
                .collect::<Vec<_>>(),
        )
        .unwrap();
        bus.add_cpu_source(0, 0, &mut cpu).unwrap();
        let run = bus
            .run(RunLimits {
                events: 5000,
                ticks: 100,
            })
            .unwrap();
        assert_eq!(run.stop, StopReason::TickLimit);
        let commits: Vec<_> = cpu
            .report()
            .commits
            .iter()
            .map(|commit| (commit.at, commit.pc, commit.instruction))
            .collect();
        let observed = (run.tick, run.layers, commits);
        if let Some((baseline_tick, baseline_layers, baseline_commits, awake_events)) =
            baseline.as_ref()
        {
            assert_eq!(observed.0, *baseline_tick);
            assert_eq!(observed.1, *baseline_layers);
            assert_eq!(observed.2, *baseline_commits);
            assert!(run.events < *awake_events);
        } else {
            baseline = Some((observed.0, observed.1, observed.2, run.events));
        }
    }
}
