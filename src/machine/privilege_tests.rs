use super::*;

const HERE: u64 = 0x8040_0000;
const MRET: u32 = 0x3020_0073;
const SRET: u32 = 0x1020_0073;
const SFENCE_VMA: u32 = 0x1200_0073;
const WFI: u32 = 0x1050_0073;

fn operation(machine: &mut Machine, instruction: u32, value: u64) -> Result<Commit, Fault> {
    let mut registers = [0; 32];
    registers[1] = value;
    let prepared = machine
        .prepare(HERE, instruction, &registers, CounterValues::default())
        .unwrap()?;
    machine.apply(prepared.effect, CounterValues::default());
    Ok(prepared.commit)
}

fn csr(machine: &mut Machine, address: u32, operand: Option<u64>) -> Result<u64, Fault> {
    let code = if operand.is_some() { 0x9173 } else { 0x2173 };
    Ok(
        operation(machine, address << 20 | code, operand.unwrap_or_default())?
            .register_write
            .unwrap()
            .1,
    )
}

fn ecall(machine: &mut Machine, pc: u64) -> u64 {
    machine
        .enter(&Fault {
            pc,
            reason: FaultReason::EnvironmentCall,
            address: None,
        })
        .unwrap()
}

#[test]
fn bare_platform_identity_and_warl_capabilities() {
    let mut m = Machine::default();
    for address in 0xf11..=0xf15 {
        assert_eq!(csr(&mut m, address, None).unwrap(), 0);
    }
    for (address, expected) in [
        (0x301, crate::riscv::isa::misa()),
        (0x302, 0x803ff),
        (0x3bf, (1 << 54) - 1),
        (0x10a, 0),
        (0x30a, 0),
        (0x180, 0),
    ] {
        csr(&mut m, address, Some(u64::MAX)).unwrap();
        assert_eq!(csr(&mut m, address, None).unwrap(), expected);
    }
}

#[test]
fn delegated_ecall_nested_machine_trap_and_both_returns() {
    let mut m = Machine::default();
    csr(&mut m, 0x305, Some(0x1001)).unwrap();
    csr(&mut m, 0x105, Some(0x2001)).unwrap();
    csr(&mut m, 0x302, Some(1 << 8)).unwrap();
    csr(&mut m, 0x341, Some(0x3000)).unwrap();
    csr(&mut m, 0x300, Some(1 << 1)).unwrap();
    assert_eq!(operation(&mut m, MRET, 0).unwrap().next_pc, 0x3000);
    assert_eq!(m.snapshot().privilege, 0);
    assert!(csr(&mut m, 0x100, None).is_err());
    assert_eq!(ecall(&mut m, 0x3000), 0x2000);
    assert_eq!(m.snapshot().privilege, 1);
    assert_eq!(csr(&mut m, 0x142, None).unwrap(), 8);
    assert_eq!(csr(&mut m, 0x141, None).unwrap(), 0x3000);
    assert_eq!(csr(&mut m, 0x100, None).unwrap() & 0x122, 0x20);
    assert!(csr(&mut m, 0x300, None).is_err());
    assert_eq!(ecall(&mut m, 0x2000), 0x1000);
    assert_eq!(m.snapshot().privilege, 3);
    assert_eq!(csr(&mut m, 0x342, None).unwrap(), 9);
    assert_eq!(operation(&mut m, MRET, 0).unwrap().next_pc, 0x2000);
    assert_eq!(m.snapshot().privilege, 1);
    assert_eq!(operation(&mut m, SRET, 0).unwrap().next_pc, 0x3000);
    assert_eq!(m.snapshot().privilege, 0);
    assert!(operation(&mut m, MRET, 0).is_err());
    assert!(operation(&mut m, SRET, 0).is_err());
}

#[test]
fn interrupt_delegation_priority_and_privilege_enable_stack() {
    let mut m = Machine::default();
    csr(&mut m, 0x305, Some(0x1001)).unwrap();
    csr(&mut m, 0x105, Some(0x2001)).unwrap();
    csr(&mut m, 0x303, Some(1 << 5)).unwrap();
    csr(&mut m, 0x304, Some((1 << 7) | (1 << 5))).unwrap();
    csr(&mut m, 0x344, Some(1 << 5)).unwrap();
    assert_eq!(m.sample_interrupt(0x40, 0), None);
    csr(&mut m, 0x300, Some(0)).unwrap();
    operation(&mut m, MRET, 0).unwrap();
    assert_eq!(m.sample_interrupt(0x40, 1 << 7), Some(0x1000 + 4 * 7));
    assert_eq!(m.snapshot().mcause, (1 << 63) | 7);
    operation(&mut m, MRET, 0).unwrap();
    assert_eq!(m.sample_interrupt(0x40, 0), Some(0x2000 + 4 * 5));
    assert_eq!(csr(&mut m, 0x142, None).unwrap(), (1 << 63) | 5);
    assert_eq!(m.sample_interrupt(0x80, 0), None);
}

#[test]
fn counter_permission_requires_both_delegations_in_user_mode() {
    let mut m = Machine::default();
    csr(&mut m, 0x306, Some(7)).unwrap();
    csr(&mut m, 0x106, Some(1 << 2)).unwrap();
    csr(&mut m, 0x300, Some(1 << 11)).unwrap();
    operation(&mut m, MRET, 0).unwrap();
    assert!(csr(&mut m, 0xc00, None).is_ok());
    assert!(csr(&mut m, 0xc01, None).is_ok());
    assert!(csr(&mut m, 0xc02, None).is_ok());
    operation(&mut m, SRET, 0).unwrap();
    assert!(csr(&mut m, 0xc00, None).is_err());
    assert!(csr(&mut m, 0xc01, None).is_err());
    assert!(csr(&mut m, 0xc02, None).is_ok());
    assert!(csr(&mut m, 0xc02, Some(1)).is_err());
}

#[test]
fn pmp_locked_tor_preserves_predecessor_and_rv64_configuration_packing() {
    let mut m = Machine::default();
    csr(&mut m, 0x3b0, Some(0x1000 / 4)).unwrap();
    csr(&mut m, 0x3b1, Some(0x1100 / 4)).unwrap();
    csr(&mut m, 0x3a0, Some(0x8900)).unwrap();
    csr(&mut m, 0x3a0, Some(0)).unwrap();
    csr(&mut m, 0x3b0, Some(0x4000 / 4)).unwrap();
    csr(&mut m, 0x3b1, Some(0x5000 / 4)).unwrap();
    assert_eq!(csr(&mut m, 0x3b0, None).unwrap(), 0x1000 / 4);
    assert_eq!(csr(&mut m, 0x3b1, None).unwrap(), 0x1100 / 4);
    assert_eq!(csr(&mut m, 0x3a0, None).unwrap(), 0x8900);
    assert!(m.check_access(HERE, 0x10fc, 4, AccessKind::Read).is_ok());
    assert!(m.check_access(HERE, 0x10fc, 4, AccessKind::Write).is_err());
    assert!(m.check_access(HERE, 0x1100, 4, AccessKind::Write).is_ok());
    assert!(m.check_access(HERE, 0x0ffc, 8, AccessKind::Read).is_err());
    assert!(csr(&mut m, 0x3a1, None).is_err());
    csr(&mut m, 0x3a2, Some(0x1f << 56)).unwrap();
    assert_eq!(csr(&mut m, 0x3a2, None).unwrap(), 0x1f << 56);
    assert!(csr(&mut m, 0x3c0, None).is_err());
}

#[test]
fn supervisor_control_traps_and_status_warl() {
    let mut m = Machine::default();
    let tvm_tw_tsr = 7 << 20;
    assert!(operation(&mut m, SFENCE_VMA, 0).is_err());
    csr(&mut m, 0x300, Some(tvm_tw_tsr | (1 << 11))).unwrap();
    operation(&mut m, MRET, 0).unwrap();
    assert_eq!(m.snapshot().privilege, 1);
    assert_eq!(csr(&mut m, 0x180, None).unwrap(), 0);
    assert!(operation(&mut m, SFENCE_VMA, 0).is_err());
    assert!(operation(&mut m, WFI, 0).is_err());
    assert!(operation(&mut m, SRET, 0).is_err());
    csr(&mut m, 0x100, Some(u64::MAX)).unwrap();
    assert_eq!(m.snapshot().mstatus & tvm_tw_tsr, 6 << 20);
    assert_eq!((m.snapshot().mstatus >> 32) & 15, 10);
}

#[test]
fn supervisor_controls_only_restrict_their_own_operations() {
    for control in [0, TVM, TW, TSR, TVM | TW | TSR] {
        let mut m = Machine::with_sv39(Sv39Config::default());
        csr(&mut m, 0x300, Some(control | (1 << 11))).unwrap();
        operation(&mut m, MRET, 0).unwrap();
        assert_eq!(csr(&mut m, 0x180, None).is_err(), control & TVM != 0);
        assert_eq!(csr(&mut m, 0x180, Some(0)).is_err(), control & TVM != 0);
        assert_eq!(
            operation(&mut m, SFENCE_VMA, 0).is_err(),
            control & TVM != 0
        );
        assert_eq!(operation(&mut m, WFI, 0).is_err(), control & TW != 0);
        assert!(operation(&mut m, MRET, 0).is_err());
        assert_eq!(operation(&mut m, SRET, 0).is_err(), control & TSR != 0);
    }
}

#[test]
fn status_aliases_share_fs_and_derive_the_read_only_dirty_summary() {
    let mut m = Machine::default();
    for (address, value, machine, supervisor) in [
        (
            0x300,
            u64::MAX,
            0x8000_000a_0062_79aa,
            0x8000_0002_0000_6122,
        ),
        (0x100, 0, 0xa_0062_1888, 0x2_0000_0000),
        (0x300, 0, 0xa_0000_0000, 0x2_0000_0000),
        (
            0x100,
            u64::MAX,
            0x8000_000a_0000_6122,
            0x8000_0002_0000_6122,
        ),
        (0x300, (1 << 63) | (1 << 13), 0xa_0000_2000, 0x2_0000_2000),
        (0x100, (1 << 63) | (2 << 13), 0xa_0000_4000, 0x2_0000_4000),
    ] {
        csr(&mut m, address, Some(value)).unwrap();
        assert_eq!(csr(&mut m, 0x300, None).unwrap(), machine);
        assert_eq!(csr(&mut m, 0x100, None).unwrap(), supervisor);
        assert_eq!(m.snapshot().mstatus, machine);
    }
}

#[test]
fn csr_forms_zero_operands_and_deferred_effects() {
    let mut m = Machine::default();
    let mut registers = [0; 32];
    registers[1] = 0x88;
    let read_write = 0x3400_9073;
    let prepared = m
        .prepare(HERE, read_write, &registers, CounterValues::default())
        .unwrap()
        .unwrap();
    assert_eq!(m.snapshot().mscratch, 0);
    assert_eq!(prepared.commit.register_write, None);
    assert!(!prepared.effect.refetch());
    m.apply(prepared.effect, CounterValues::default());
    assert_eq!(csr(&mut m, 0x340, None), Ok(0x88));
    operation(&mut m, 0x3400_e073, 0).unwrap();
    assert_eq!(m.snapshot().mscratch, 0x89);
    operation(&mut m, 0x3404_7073, 0).unwrap();
    assert_eq!(m.snapshot().mscratch, 0x81);
    operation(&mut m, 0x3400_b073, 0x80).unwrap();
    assert_eq!(m.snapshot().mscratch, 1);
    operation(&mut m, 0x3400_5073, 0).unwrap();
    assert_eq!(m.snapshot().mscratch, 0);
    assert!(csr(&mut m, 0xf14, None).is_ok());
    assert!(operation(&mut m, 0xf140_a073, 0).is_err());
    assert!(operation(&mut m, 0xf140_1073, 0).is_err());
    assert!(csr(&mut m, 0xfff, None).is_err());
    csr(&mut m, 0x305, Some(0x123)).unwrap();
    csr(&mut m, 0x341, Some(0x987)).unwrap();
    assert_eq!((m.snapshot().mtvec, m.snapshot().mepc), (0x121, 0x984));
}

#[test]
fn machine_trap_stack_metadata_and_level_sensitive_timer() {
    let mut m = Machine::default();
    csr(&mut m, 0x305, Some(0x1000)).unwrap();
    csr(&mut m, 0x300, Some(MIE)).unwrap();
    assert!(!m.interrupt_eligible(1 << 7));
    assert_eq!(m.sample_interrupt(0x400, 1 << 7), None);
    assert_eq!(csr(&mut m, 0x344, None).unwrap(), 128);
    csr(&mut m, 0x304, Some(128)).unwrap();
    assert!(m.interrupt_eligible(1 << 7));
    assert_eq!(m.sample_interrupt(0x400, 1 << 7), Some(0x1000));
    let state = m.snapshot();
    assert_eq!(
        (state.mepc, state.mcause, state.mtval),
        (0x400, (1 << 63) | 7, 0)
    );
    assert_eq!(state.mstatus & (MIE | MPIE | MPP), MPIE | MPP);
    assert_eq!(m.sample_interrupt(0x1000, 1 << 7), None);
    csr(&mut m, 0x344, Some(0)).unwrap();
    assert_eq!(csr(&mut m, 0x344, None).unwrap(), 128);
    assert_eq!(operation(&mut m, MRET, 0).unwrap().next_pc, 0x400);
    assert_eq!(m.snapshot().mstatus & (MIE | MPIE | MPP), MIE | MPIE);
    assert_eq!(m.sample_interrupt(0x400, 1 << 7), Some(0x1000));
    operation(&mut m, MRET, 0).unwrap();
    assert_eq!(m.sample_interrupt(0x400, 0), None);
    assert_eq!(csr(&mut m, 0x344, None).unwrap(), 0);
    for (reason, address, cause, value) in [
        (
            FaultReason::IllegalInstruction(0xffff_ffff),
            None,
            2,
            0xffff_ffff,
        ),
        (FaultReason::IllegalInstruction(0xabcd_0001), None, 2, 1),
        (FaultReason::IllegalInstruction(0xabcd_0000), None, 2, 0),
        (
            FaultReason::IllegalInstruction(0xabcd_8002),
            None,
            2,
            0x8002,
        ),
        (FaultReason::Misaligned(AccessKind::Write), Some(17), 6, 17),
        (FaultReason::Breakpoint, None, 3, HERE),
    ] {
        assert_eq!(
            m.enter(&Fault {
                pc: HERE,
                reason,
                address
            }),
            Some(0x1000)
        );
        assert_eq!((m.snapshot().mcause, m.snapshot().mtval), (cause, value));
    }
}

#[test]
fn pmp_na4_napot_priority_mprv_and_all_byte_matching() {
    use AccessKind::{Fetch, Read, Write};
    let mut m = Machine::default();
    csr(&mut m, 0x3b0, Some(0x1004 / 4)).unwrap();
    csr(&mut m, 0x3b1, Some((0x1000 / 4) | 1)).unwrap();
    csr(&mut m, 0x3a0, Some(0x1f11)).unwrap();
    assert!(m.check_access(HERE, 0x1000, 8, Read).is_err());
    assert!(m.check_access(HERE, 0x1004, 4, Write).is_ok());
    csr(&mut m, 0x300, Some(MPRV | (1 << 11))).unwrap();
    assert!(m.check_access(HERE, 0x1004, 4, Write).is_err());
    assert!(m.check_access(HERE, 0x1004, 4, Fetch).is_ok());
    assert!(m.check_access(HERE, 0x1004, 4, Read).is_ok());
    assert!(m.check_access(HERE, 0x1008, 8, Write).is_ok());
    assert!(m.check_access(HERE, 0x1010, 4, Write).is_err());
    operation(&mut m, MRET, 0).unwrap();
    assert_eq!(m.snapshot().mstatus & MPRV, 0);
    assert!(m.check_access(HERE, 0x1004, 4, Fetch).is_err());
    assert!(m.check_access(HERE, 0x1008, 4, Fetch).is_ok());
    assert!(m.check_access(HERE, u64::MAX - 1, 4, Read).is_err());
}

#[test]
fn counter_writes_use_commit_boundary_and_inhibit_preserves_values() {
    let mut m = Machine::default();
    let before = CounterValues {
        cycle: 14,
        time: 6,
        instret: 3,
    };
    let boundary = CounterValues {
        cycle: 18,
        time: 8,
        instret: 3,
    };
    let after = CounterValues {
        cycle: 21,
        time: 10,
        instret: 4,
    };
    let mut registers = [0; 32];
    registers[1] = 100;
    let pending = m
        .prepare(HERE, 0xb020_9173, &registers, before)
        .unwrap()
        .unwrap();
    assert_eq!(pending.commit.register_write, Some((2, 3)));
    m.apply(pending.effect, boundary);
    assert_eq!(m.read(0xc02, after), Some(100));
    registers[1] = 5;
    let pending = m
        .prepare(HERE, 0x3200_9173, &registers, after)
        .unwrap()
        .unwrap();
    m.apply(pending.effect, after);
    let later = CounterValues {
        cycle: 100,
        time: 52,
        instret: 12,
    };
    assert_eq!(m.read(0xc00, later), Some(21));
    assert_eq!(m.read(0xc01, later), Some(52));
    assert_eq!(m.read(0xc02, later), Some(101));
    registers[1] = 0;
    let pending = m
        .prepare(HERE, 0x3200_9173, &registers, later)
        .unwrap()
        .unwrap();
    m.apply(pending.effect, later);
    let again = CounterValues {
        cycle: 105,
        time: 54,
        instret: 15,
    };
    assert_eq!(m.read(0xc00, again), Some(26));
    assert_eq!(m.read(0xc02, again), Some(103));
}

#[test]
fn mip_read_modify_write_never_latches_external_interrupts() {
    let mut m = Machine::default();
    let external = 1 << 9;
    let software = 1 << 1;
    assert_eq!(m.sample_interrupt(HERE, external), None);
    for op in [2, 3, 6, 7] {
        let source = if op < 4 { 1 } else { 2 };
        let instruction = 0x3440_0173 | (op << 12) | (source << 15);
        let before = external | if op & 1 == 0 { 0 } else { software };
        let commit = operation(&mut m, instruction, software).unwrap();
        assert_eq!(commit.register_write, Some((2, before)));
        assert_eq!(m.sample_interrupt(HERE, 0), None);
        assert_eq!(m.snapshot().mip, if op & 1 == 0 { software } else { 0 });
        assert_eq!(m.sample_interrupt(HERE, external), None);
    }
}
