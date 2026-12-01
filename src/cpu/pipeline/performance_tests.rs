use super::tests::drive;
use super::*;

#[test]
fn steady_streams_retire_each_cycle_without_false_dependencies() {
    for (word, expected) in [(0x00108093, 127), (0x00100093, 0), (0x00100013, 0)] {
        let mut words = vec![word; 128];
        words.push(0);
        let (cpu, _) = drive(&words, u64::MAX, ResponseResult::WriteAck);
        let commits = cpu.report().commits;
        assert_eq!(commits.len(), 128);
        assert!(commits.windows(2).all(|c| c[1].at - c[0].at == 1));
        let c = cpu.cpu_counters(cpu.last_event);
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
            ResponseResult::ReadData(256u64.to_le_bytes().to_vec()),
        );
        let c = cpu.cpu_counters(cpu.last_event);
        assert_eq!(c[&format!("pipeline.bypass.mem_load.{role}")], 1);
        assert_eq!(c["pipeline.load_dependency_wait"], 6);
        assert_eq!(c["pipeline.load_ready_blocked"], 0);
        assert_eq!(c["pipeline.stage.ex.blocked"], 13);
    }
}

#[test]
fn recovery_histogram_ends_at_first_correct_path_retirement() {
    let (cpu, _) = drive(
        &[0x00000463, 0x00100093, 0x00200113, 0],
        u64::MAX,
        ResponseResult::WriteAck,
    );
    let c = cpu.cpu_counters(cpu.last_event);
    assert_eq!(c["pipeline.conditional_branches"], 1);
    assert_eq!(c["pipeline.conditional_redirects"], 1);
    assert_eq!(c["pipeline.recovery.5_8"], 1);
    assert_eq!(c["pipeline.recovery_cycles"], 5);
    assert_eq!(
        cpu.report()
            .commits
            .iter()
            .map(|c| c.at)
            .collect::<Vec<_>>(),
        [5, 8]
    );
}

#[test]
fn independent_registers_and_wb_register_file_path() {
    let words: Vec<_> = (0..128)
        .map(|i| if i % 2 == 0 { 0x00108093 } else { 0x00110113 })
        .chain([0])
        .collect();
    let (cpu, _) = drive(&words, u64::MAX, ResponseResult::WriteAck);
    let c = cpu.cpu_counters(cpu.last_event);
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
        let c = cpu.cpu_counters(cpu.last_event);
        let expected = [16, 0, 8][pattern];
        assert_eq!(c["pipeline.conditional_branches"], 16);
        assert_eq!(c["pipeline.conditional_redirects"], expected);
        assert_eq!(c["pipeline.recovery_started"], expected);
        assert_eq!(c["pipeline.recovery_completed"], expected);
        assert_eq!(c["pipeline.recovery.5_8"], expected);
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
    let c = cpu.cpu_counters(cpu.last_event);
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
    let c = cpu.cpu_counters(cpu.last_event);
    assert_eq!(c["pipeline.bypass.mem_alu.branch_rs1"], 1);
    assert_eq!(c["pipeline.bypass.mem_alu.branch_rs2"], 1);
}

#[test]
fn late_fetch_recovery_latency_and_unfinished_recovery() {
    let (cpu, _) = super::tests::drive_with_fetch_latency(
        &[0x00000463, 0, 0x00100113, 0],
        u64::MAX,
        ResponseResult::WriteAck,
        |address| if address == 4 { 12 } else { 1 },
    );
    let c = cpu.cpu_counters(cpu.last_event);
    assert_eq!(c["pipeline.recovery.9_16"], 1);
    assert_eq!(c["pipeline.recovery_cycles"], 15);
    assert_eq!(c["pipeline.recovery_completed"], 1);
    let (cpu, _) = drive(&[0x00000463, 0, 0], u64::MAX, ResponseResult::WriteAck);
    let c = cpu.cpu_counters(cpu.last_event);
    assert_eq!(c["pipeline.recovery_started"], 1);
    assert_eq!(c["pipeline.recovery_completed"], 0);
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
        ResponseResult::ReadData(41u64.to_le_bytes().to_vec()),
    );
    let c = cpu.cpu_counters(cpu.last_event);
    assert_eq!(cpu.arch.registers[4], 42);
    assert_eq!(c["pipeline.bypass.wb_load.alu_rs1"], 1);
    assert_eq!(c["pipeline.bypass.mem_alu.alu_rs2"], 1);
    let (cpu, _) = drive(
        &[0x00013003, 0x00100093, 0],
        u64::MAX,
        ResponseResult::ReadData(41u64.to_le_bytes().to_vec()),
    );
    let c = cpu.cpu_counters(cpu.last_event);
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
    let c = cpu.cpu_counters(cpu.last_event);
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
    let c = cpu.cpu_counters(cpu.last_event);
    assert_eq!(c["pipeline.conditional_branches"], 1);
    assert_eq!(c["pipeline.conditional_redirects"], 0);
    assert_eq!(c["pipeline.commit_gap.1"], 1);
}
