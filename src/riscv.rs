#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum AccessKind {
    Fetch,
    Read,
    Write,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum FaultReason {
    IllegalInstruction(u32),
    EnvironmentCall,
    Breakpoint,
    Misaligned(AccessKind),
    AccessFault(AccessKind),
    PageFault(AccessKind),
    ResponseMismatch(AccessKind),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Fault {
    pub pc: u64,
    pub reason: FaultReason,
    pub address: Option<u64>,
}

#[derive(Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Access {
    Atomic {
        address: u64,
        kind: crate::memory::AtomicKind,
        width: crate::memory::AtomicWidth,
        operand: u64,
    },
    Read {
        address: u64,
        size: usize,
    },
    Write {
        address: u64,
        data: Vec<u8>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Response<'a> {
    ReadData(&'a [u8]),
    WriteAck,
    Fault,
}

impl<'a> Response<'a> {
    pub(crate) fn from_memory(
        result: &'a crate::memory::ResponseResult,
    ) -> (Self, Option<crate::memory::Fault>) {
        use crate::memory::ResponseResult;
        match result {
            ResponseResult::ReadData(data) => (Self::ReadData(data), None),
            ResponseResult::WriteAck => (Self::WriteAck, None),
            ResponseResult::Fault(fault) => (Self::Fault, Some(*fault)),
        }
    }

    pub(crate) fn read_exact<const N: usize>(
        self,
        pc: u64,
        address: u64,
        kind: AccessKind,
    ) -> Result<[u8; N], Fault> {
        if let Self::ReadData(bytes) = self
            && let Ok(data) = bytes.try_into()
        {
            return Ok(data);
        }
        Err(response_fault(pc, address, kind, self))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Commit {
    pub pc: u64,
    pub instruction: u32,
    pub next_pc: u64,
    pub register_write: Option<(usize, u64)>,
}

impl Commit {
    pub fn apply(&self, pc: &mut u64, registers: &mut [u64; 32]) {
        if let Some((rd, value)) = self.register_write {
            registers[rd] = value;
        }
        registers[0] = 0;
        *pc = self.next_pc;
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Step {
    Commit(Commit),
    Memory(Pending),
}

#[derive(Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Pending {
    access: Access,
    commit: Commit,
    load_rd: usize,
    signed: bool,
}

pub(crate) const ECALL_WORD: u32 = 0x0000_0073;
pub(crate) const EBREAK_WORD: u32 = 0x0010_0073;
pub(crate) const WFI_WORD: u32 = 0x1050_0073;

mod decode;
pub mod isa;
mod multiply;
pub(crate) use decode::{Class, Decoded, ReturnStackAction};

impl Pending {
    pub(crate) fn pc(&self) -> u64 {
        self.commit.pc
    }

    pub(crate) fn location(&self) -> (u64, usize, AccessKind) {
        match self.access() {
            Access::Read { address, size } => (*address, *size, AccessKind::Read),
            Access::Write { address, data } => (*address, data.len(), AccessKind::Write),
            Access::Atomic {
                address,
                kind,
                width,
                ..
            } => (
                *address,
                width.bytes(),
                if *kind == crate::memory::AtomicKind::LoadReserved {
                    AccessKind::Read
                } else {
                    AccessKind::Write
                },
            ),
        }
    }

    pub(crate) fn load_destination(&self) -> Option<usize> {
        (self.load_rd != 0).then_some(self.load_rd)
    }

    pub fn access(&self) -> &Access {
        &self.access
    }

    pub fn complete(mut self, response: Response<'_>) -> Result<Commit, Fault> {
        let (address, size, kind) = self.location();
        match (&self.access, response) {
            (Access::Read { .. } | Access::Atomic { .. }, Response::ReadData(bytes))
                if bytes.len() == size =>
            {
                let mut data = [0; 8];
                data[..size].copy_from_slice(bytes);
                let value = u64::from_le_bytes(data);
                if self.load_rd != 0 {
                    let value = if self.signed {
                        sign_extend(value, size * 8)
                    } else {
                        value
                    };
                    self.commit.register_write = Some((self.load_rd, value));
                }
                return Ok(self.commit);
            }
            (Access::Write { .. }, Response::WriteAck) => return Ok(self.commit),
            _ => (),
        }
        Err(response_fault(self.commit.pc, address, kind, response))
    }
}

pub fn fetch_address(pc: u64) -> Result<u64, Fault> {
    check_alignment(pc, pc, 4, AccessKind::Fetch)?;
    Ok(pc)
}

pub fn finish_fetch(pc: u64, response: Response<'_>) -> Result<u32, Fault> {
    fetch_address(pc)?;
    response
        .read_exact(pc, pc, AccessKind::Fetch)
        .map(u32::from_le_bytes)
}

pub fn execute(pc: u64, instruction: u32, registers: &[u64; 32]) -> Result<Step, Fault> {
    let decoded = Decoded::new(instruction);
    decoded.execute(pc, decoded.read(registers))
}

impl Decoded {
    pub(crate) fn instruction_fence(&self) -> bool {
        matches!(self.operation, riscv_isa::Instruction::FENCE_I)
    }

    fn is_sfence_vma(word: u32) -> bool {
        word & 0xfe00_7fff == 0x1200_0073
    }

    pub(crate) fn fence(&self) -> bool {
        self.class == Class::Barrier || self.instruction_fence() || Self::is_sfence_vma(self.word)
    }

    pub(crate) fn direct_target(&self, pc: u64) -> Option<u64> {
        use riscv_isa::Instruction::*;
        match self.operation {
            JAL { offset, .. }
            | BEQ { offset, .. }
            | BNE { offset, .. }
            | BLT { offset, .. }
            | BGE { offset, .. }
            | BLTU { offset, .. }
            | BGEU { offset, .. } => Some(pc.wrapping_add(offset as u64)),
            _ => None,
        }
    }

    pub(crate) fn branch_taken(&self, [lhs, rhs]: [u64; 2]) -> Option<bool> {
        use riscv_isa::Instruction::*;
        match self.operation {
            BEQ { .. } => Some(lhs == rhs),
            BNE { .. } => Some(lhs != rhs),
            BLT { .. } => Some((lhs as i64) < rhs as i64),
            BGE { .. } => Some(lhs as i64 >= rhs as i64),
            BLTU { .. } => Some(lhs < rhs),
            BGEU { .. } => Some(lhs >= rhs),
            _ => None,
        }
    }

    pub(crate) fn execute(&self, pc: u64, [lhs, rhs]: [u64; 2]) -> Result<Step, Fault> {
        use riscv_isa::Instruction::*;
        fetch_address(pc)?;
        let instruction = self.word;
        let word = |value: u32| value as i32 as u64;
        let mut commit = Commit {
            pc,
            instruction,
            next_pc: pc.wrapping_add(4),
            register_write: None,
        };
        let load = |rd, offset: i32, size, signed, commit| {
            let address = lhs.wrapping_add(offset as u64);
            check_alignment(pc, address, size, AccessKind::Read)?;
            Ok(Step::Memory(Pending {
                access: Access::Read { address, size },
                commit,
                load_rd: rd as usize,
                signed,
            }))
        };
        let store = |offset: i32, size, commit| {
            let address = lhs.wrapping_add(offset as u64);
            check_alignment(pc, address, size, AccessKind::Write)?;
            Ok(Step::Memory(Pending {
                access: Access::Write {
                    address,
                    data: rhs.to_le_bytes()[..size].to_vec(),
                },
                commit,
                load_rd: 0,
                signed: false,
            }))
        };
        let write = match self.operation {
            // The decoder supplies an unshifted U immediate and signed byte offsets.
            LUI { rd, imm } => Some((rd, word(imm << 12))),
            AUIPC { rd, imm } => Some((rd, pc.wrapping_add(word(imm << 12)))),
            JAL { rd, .. } => {
                let link = commit.next_pc;
                commit.next_pc = self.direct_target(pc).expect("JAL target");
                Some((rd, link))
            }
            JALR { rd, offset, .. } => {
                let link = commit.next_pc;
                commit.next_pc = lhs.wrapping_add(offset as u64) & !1;
                Some((rd, link))
            }
            BEQ { .. } | BNE { .. } | BLT { .. } | BGE { .. } | BLTU { .. } | BGEU { .. } => {
                if self.branch_taken([lhs, rhs]).expect("conditional branch") {
                    commit.next_pc = self.direct_target(pc).expect("branch target");
                }
                None
            }
            LB { rd, offset, .. } => return load(rd, offset, 1, true, commit),
            LH { rd, offset, .. } => return load(rd, offset, 2, true, commit),
            LW { rd, offset, .. } => return load(rd, offset, 4, true, commit),
            LD { rd, offset, .. } => return load(rd, offset, 8, true, commit),
            LBU { rd, offset, .. } => return load(rd, offset, 1, false, commit),
            LHU { rd, offset, .. } => return load(rd, offset, 2, false, commit),
            LWU { rd, offset, .. } => return load(rd, offset, 4, false, commit),
            SB { offset, .. } => return store(offset, 1, commit),
            SH { offset, .. } => return store(offset, 2, commit),
            SW { offset, .. } => return store(offset, 4, commit),
            SD { offset, .. } => return store(offset, 8, commit),
            ADDI { rd, imm, .. } => Some((rd, lhs.wrapping_add(imm as u64))),
            SLTI { rd, imm, .. } => Some((rd, u64::from((lhs as i64) < i64::from(imm)))),
            SLTIU { rd, imm, .. } => Some((rd, u64::from(lhs < imm as u64))),
            XORI { rd, imm, .. } => Some((rd, lhs ^ imm as u64)),
            ORI { rd, imm, .. } => Some((rd, lhs | imm as u64)),
            ANDI { rd, imm, .. } => Some((rd, lhs & imm as u64)),
            ADDIW { rd, imm, .. } => Some((rd, word((lhs as u32).wrapping_add(imm as u32)))),
            SLLI { rd, shamt, .. } => Some((rd, lhs << shamt)),
            SRLI { rd, shamt, .. } => Some((rd, lhs >> shamt)),
            SRAI { rd, shamt, .. } => Some((rd, ((lhs as i64) >> shamt) as u64)),
            SLLIW { rd, shamt, .. } => Some((rd, word((lhs as u32) << shamt))),
            SRLIW { rd, shamt, .. } => Some((rd, word((lhs as u32) >> shamt))),
            SRAIW { rd, shamt, .. } => Some((rd, ((lhs as i32) >> shamt) as u64)),
            ADD { rd, .. } => Some((rd, lhs.wrapping_add(rhs))),
            SUB { rd, .. } => Some((rd, lhs.wrapping_sub(rhs))),
            SLL { rd, .. } => Some((rd, lhs << (rhs & 63))),
            SLT { rd, .. } => Some((rd, u64::from((lhs as i64) < rhs as i64))),
            SLTU { rd, .. } => Some((rd, u64::from(lhs < rhs))),
            XOR { rd, .. } => Some((rd, lhs ^ rhs)),
            SRL { rd, .. } => Some((rd, lhs >> (rhs & 63))),
            SRA { rd, .. } => Some((rd, ((lhs as i64) >> (rhs & 63)) as u64)),
            OR { rd, .. } => Some((rd, lhs | rhs)),
            AND { rd, .. } => Some((rd, lhs & rhs)),
            ADDW { rd, .. } => Some((rd, word((lhs as u32).wrapping_add(rhs as u32)))),
            SUBW { rd, .. } => Some((rd, word((lhs as u32).wrapping_sub(rhs as u32)))),
            SLLW { rd, .. } => Some((rd, word((lhs as u32) << (rhs & 31)))),
            SRLW { rd, .. } => Some((rd, word((lhs as u32) >> (rhs & 31)))),
            SRAW { rd, .. } => Some((rd, ((lhs as i32) >> (rhs & 31)) as u64)),
            FENCE { .. } | FENCE_I => None,
            // 0.3.1 decodes fm=0. RV64I treats the other FENCE modes (including TSO)
            // as normal fences; all prior transactions have completed here.
            UNIMP if self.class == Class::Barrier => None,
            other => {
                if let Some(kind) = self.atomic_kind() {
                    let width = if instruction & 0x1000 == 0 {
                        crate::memory::AtomicWidth::Word
                    } else {
                        crate::memory::AtomicWidth::Double
                    };
                    let pending = Pending {
                        access: Access::Atomic {
                            address: lhs,
                            kind,
                            width,
                            operand: rhs,
                        },
                        commit,
                        load_rd: ((instruction >> 7) & 31) as usize,
                        signed: true,
                    };
                    check_alignment(pc, lhs, width.bytes(), pending.location().2)?;
                    return Ok(Step::Memory(pending));
                }
                if let Some((rd, value)) = multiply::execute(other, lhs, rhs) {
                    commit.register_write = (rd != 0).then_some((rd as usize, value));
                    return Ok(Step::Commit(commit));
                }
                let reason = match other {
                    ECALL => FaultReason::EnvironmentCall,
                    EBREAK => FaultReason::Breakpoint,
                    _ => FaultReason::IllegalInstruction(instruction),
                };
                return Err(Fault {
                    pc,
                    reason,
                    address: None,
                });
            }
        };
        check_alignment(pc, commit.next_pc, 4, AccessKind::Fetch)?;
        if let Some((rd, value)) = write
            && rd != 0
        {
            commit.register_write = Some((rd as usize, value));
        }
        Ok(Step::Commit(commit))
    }
}

fn sign_extend(value: u64, bits: usize) -> u64 {
    let shift = 64 - bits;
    (((value << shift) as i64) >> shift) as u64
}

fn check_alignment(pc: u64, address: u64, size: usize, kind: AccessKind) -> Result<(), Fault> {
    if address & (size as u64 - 1) == 0 {
        Ok(())
    } else {
        Err(Fault {
            pc,
            reason: FaultReason::Misaligned(kind),
            address: Some(address),
        })
    }
}

fn response_fault(pc: u64, address: u64, kind: AccessKind, response: Response<'_>) -> Fault {
    let reason = match response {
        Response::Fault => FaultReason::AccessFault(kind),
        _ => FaultReason::ResponseMismatch(kind),
    };
    Fault {
        pc,
        reason,
        address: Some(address),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn immediate(opcode: u32, funct3: u32, imm: i32) -> u32 {
        ((imm as u32 & 0xfff) << 20) | (1 << 15) | (funct3 << 12) | (3 << 7) | opcode
    }

    fn register(opcode: u32, funct3: u32, funct7: u32) -> u32 {
        (funct7 << 25) | (2 << 20) | (1 << 15) | (funct3 << 12) | (3 << 7) | opcode
    }

    fn commit(pc: u64, instruction: u32, regs: &[u64; 32]) -> Commit {
        let Step::Commit(commit) = execute(pc, instruction, regs).unwrap() else {
            panic!("expected an immediate commit: {instruction:08x}");
        };
        commit
    }

    fn pending(pc: u64, instruction: u32, regs: &[u64; 32]) -> Pending {
        let Step::Memory(pending) = execute(pc, instruction, regs).unwrap() else {
            panic!("expected a memory intent: {instruction:08x}");
        };
        pending
    }

    #[test]
    fn integer_immediates_and_x0() {
        let mut regs = [0; 32];
        regs[0] = 123;
        regs[1] = u64::MAX;
        let cases = [
            (immediate(0x13, 0, 2), 1), // ADDI wraps
            (immediate(0x13, 1, 63), 0x8000_0000_0000_0000),
            (immediate(0x13, 2, 1), 1),
            (immediate(0x13, 3, -2), 0),
            (immediate(0x13, 4, -2), 1),
            (immediate(0x13, 5, 63), 1),
            (immediate(0x13, 5, 0x43f), u64::MAX),
            (immediate(0x13, 6, 0), u64::MAX),
            (
                immediate(0x13, 7, 0xabc_i32 - 0x1000),
                0xffff_ffff_ffff_fabc,
            ),
            (0x8000_01b7, 0xffff_ffff_8000_0000), // LUI
            (0xffff_f197, 0x200),                 // AUIPC x3, -4096 at 0x1200
            (0x0070_0193, 7),                     // ADDI x3, x0, 7
        ];
        for (instruction, value) in cases {
            let mut pc = 0x1200;
            let next = commit(pc, instruction, &regs);
            assert_eq!(next.instruction, instruction);
            assert_eq!(next.pc, 0x1200);
            assert_eq!(next.register_write, Some((3, value)), "{instruction:08x}");
            let mut committed_regs = regs;
            next.apply(&mut pc, &mut committed_regs);
            assert_eq!(
                (pc, committed_regs[3], committed_regs[0]),
                (0x1204, value, 0)
            );
        }
        assert_eq!(commit(0, 0x0010_0013, &regs).register_write, None);
        assert_eq!(commit(u64::MAX - 3, 0x0000_0013, &regs).next_pc, 0);
    }

    #[test]
    fn integer_register_operations_use_xlen() {
        let mut regs = [0; 32];
        regs[1] = 0x8000_0000_0000_0001;
        regs[2] = 66;
        let cases = [
            (0, 0, 0x8000_0000_0000_0043),
            (0, 0x20, 0x7fff_ffff_ffff_ffbf),
            (1, 0, 4),
            (2, 0, 1),
            (3, 0, 0),
            (4, 0, 0x8000_0000_0000_0043),
            (5, 0, 0x2000_0000_0000_0000),
            (5, 0x20, 0xe000_0000_0000_0000),
            (6, 0, 0x8000_0000_0000_0043),
            (7, 0, 0),
        ];
        for (funct3, funct7, value) in cases {
            let instruction = register(0x33, funct3, funct7);
            assert_eq!(
                commit(0, instruction, &regs).register_write,
                Some((3, value)),
                "{instruction:08x}"
            );
        }
    }

    #[test]
    fn word_operations_truncate_mask_and_sign_extend() {
        let mut regs = [0; 32];
        regs[1] = 0xdead_beef_8000_0001;
        regs[2] = 32;
        let cases = [
            (immediate(0x1b, 0, -1), 0xffff_ffff_8000_0000),
            (immediate(0x1b, 1, 31), 0xffff_ffff_8000_0000),
            (immediate(0x1b, 5, 31), 1),
            (immediate(0x1b, 5, 0x41f), u64::MAX),
            (register(0x3b, 0, 0), 0xffff_ffff_8000_0021),
            (register(0x3b, 0, 0x20), 0x7fff_ffe1),
            (register(0x3b, 1, 0), 0xffff_ffff_8000_0001),
            (register(0x3b, 5, 0), 0xffff_ffff_8000_0001),
            (register(0x3b, 5, 0x20), 0xffff_ffff_8000_0001),
        ];
        for (instruction, value) in cases {
            assert_eq!(
                commit(0, instruction, &regs).register_write,
                Some((3, value)),
                "{instruction:08x}"
            );
        }
    }

    #[test]
    fn branches_compare_and_only_check_taken_targets() {
        let mut regs = [0; 32];
        regs[1] = u64::MAX;
        regs[2] = 1;
        for (funct3, next) in [
            (0, 0x1004),
            (1, 0xff8),
            (4, 0xff8),
            (5, 0x1004),
            (6, 0x1004),
            (7, 0xff8),
        ] {
            // B<cond> x1,x2,-8
            let instruction = 0xfe20_8ce3 | (funct3 << 12);
            let commit = commit(0x1000, instruction, &regs);
            assert_eq!(
                (commit.next_pc, commit.register_write),
                (next, None),
                "{instruction:08x}"
            );
        }
        // BEQ x1,x2,+2 is initially not taken, then taken after a register change.
        assert_eq!(commit(0x1000, 0x0020_8163, &regs).next_pc, 0x1004);
        regs[2] = u64::MAX;
        assert_eq!(
            execute(0x1000, 0x0020_8163, &regs),
            Err(Fault {
                pc: 0x1000,
                reason: FaultReason::Misaligned(AccessKind::Fetch),
                address: Some(0x1002),
            })
        );
    }

    #[test]
    fn jumps_compute_target_and_link_before_register_write() {
        let mut regs = [0; 32];
        let jal = commit(0x1000, 0xff9f_f1ef, &regs); // JAL x3,-8
        assert_eq!(
            (jal.next_pc, jal.register_write),
            (0xff8, Some((3, 0x1004)))
        );
        regs[1] = 0x200d;
        let jalr = commit(0x1000, 0xffc0_80e7, &regs); // JALR x1,-4(x1)
        assert_eq!(
            (jalr.next_pc, jalr.register_write),
            (0x2008, Some((1, 0x1004)))
        );
        regs[1] = 0x200f;
        assert_eq!(
            execute(0x1000, 0xffc0_80e7, &regs),
            Err(Fault {
                pc: 0x1000,
                reason: FaultReason::Misaligned(AccessKind::Fetch),
                address: Some(0x200a),
            })
        );
    }

    #[test]
    fn loads_complete_with_width_and_extension_from_little_endian_data() {
        let mut regs = [0; 32];
        regs[1] = 0x1010;
        let bytes = [0x81, 0x82, 0x83, 0x84, 0x85, 0x86, 0x87, 0x88];
        let cases = [
            (0, 1, 0xffff_ffff_ffff_ff81),
            (1, 2, 0xffff_ffff_ffff_8281),
            (2, 4, 0xffff_ffff_8483_8281),
            (3, 8, 0x8887_8685_8483_8281),
            (4, 1, 0x81),
            (5, 2, 0x8281),
            (6, 4, 0x8483_8281),
        ];
        for (funct3, size, value) in cases {
            let wait = pending(0x800, immediate(0x03, funct3, -8), &regs);
            assert_eq!(
                wait.access(),
                &Access::Read {
                    address: 0x1008,
                    size
                }
            );
            let completed = wait.complete(Response::ReadData(&bytes[..size])).unwrap();
            assert_eq!(
                (completed.next_pc, completed.register_write),
                (0x804, Some((3, value)))
            );
        }
        regs[1] = u64::MAX;
        let wait = pending(0x800, 0x0010_c003, &regs); // LBU x0,1(x1)
        assert_eq!(
            wait.access(),
            &Access::Read {
                address: 0,
                size: 1
            }
        );
        assert_eq!(
            wait.complete(Response::ReadData(&[0xff]))
                .unwrap()
                .register_write,
            None
        );
    }

    #[test]
    fn stores_issue_owned_low_bytes_and_acknowledge_before_commit() {
        let mut regs = [0; 32];
        regs[1] = 0x1010;
        regs[2] = 0x8877_6655_4433_2211;
        let expected = [0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88];
        for (funct3, size) in [(0, 1), (1, 2), (2, 4), (3, 8)] {
            let instruction = 0xfe20_8c23 | (funct3 << 12); // S<width> x2,-8(x1)
            let wait = pending(0x800, instruction, &regs);
            assert_eq!(
                wait.access(),
                &Access::Write {
                    address: 0x1008,
                    data: expected[..size].to_vec()
                }
            );
            assert_eq!(
                wait.complete(Response::WriteAck).unwrap(),
                Commit {
                    pc: 0x800,
                    instruction,
                    next_pc: 0x804,
                    register_write: None,
                }
            );
        }
    }

    #[test]
    fn memory_faults_name_origin_pc_operation_and_address() {
        let mut regs = [0; 32];
        regs[1] = 0x1001;
        assert_eq!(
            execute(0x800, 0x0000_a183, &regs),
            Err(Fault {
                pc: 0x800,
                reason: FaultReason::Misaligned(AccessKind::Read),
                address: Some(0x1001),
            })
        );
        assert_eq!(
            execute(0x800, 0x0020_b023, &regs),
            Err(Fault {
                pc: 0x800,
                reason: FaultReason::Misaligned(AccessKind::Write),
                address: Some(0x1001),
            })
        );
        regs[1] = 0x1000;
        assert_eq!(
            pending(0x800, 0x0000_a003, &regs).complete(Response::Fault),
            Err(Fault {
                pc: 0x800,
                reason: FaultReason::AccessFault(AccessKind::Read),
                address: Some(0x1000),
            })
        );
        assert_eq!(
            pending(0x800, 0x0020_b023, &regs).complete(Response::Fault),
            Err(Fault {
                pc: 0x800,
                reason: FaultReason::AccessFault(AccessKind::Write),
                address: Some(0x1000),
            })
        );
        assert_eq!(
            pending(0x800, 0x0000_a183, &regs).complete(Response::ReadData(&[0; 2])),
            Err(Fault {
                pc: 0x800,
                reason: FaultReason::ResponseMismatch(AccessKind::Read),
                address: Some(0x1000),
            })
        );
        assert_eq!(
            pending(0x800, 0x0020_b023, &regs).complete(Response::ReadData(&[0; 8])),
            Err(Fault {
                pc: 0x800,
                reason: FaultReason::ResponseMismatch(AccessKind::Write),
                address: Some(0x1000),
            })
        );
    }

    #[test]
    fn fetch_checks_alignment_response_shape_and_byte_order() {
        assert_eq!(fetch_address(0x1080), Ok(0x1080));
        assert_eq!(
            fetch_address(0x1082),
            Err(Fault {
                pc: 0x1082,
                reason: FaultReason::Misaligned(AccessKind::Fetch),
                address: Some(0x1082),
            })
        );
        assert_eq!(
            finish_fetch(0x1080, Response::ReadData(&[0x93, 0x01, 0x70, 0])),
            Ok(0x0070_0193)
        );
        assert_eq!(
            finish_fetch(0x1080, Response::Fault),
            Err(Fault {
                pc: 0x1080,
                reason: FaultReason::AccessFault(AccessKind::Fetch),
                address: Some(0x1080),
            })
        );
        assert_eq!(
            finish_fetch(0x1080, Response::WriteAck),
            Err(Fault {
                pc: 0x1080,
                reason: FaultReason::ResponseMismatch(AccessKind::Fetch),
                address: Some(0x1080),
            })
        );
    }

    #[test]
    fn fences_produce_sequential_commits_and_system_instructions_report_the_cause() {
        let regs = [0; 32];
        for instruction in [
            0x0ff0_000f,
            0x8330_000f,
            0xf420_808f,
            0x0000_100f,
            0x8330_100f,
        ] {
            let fence = commit(0x100, instruction, &regs);
            assert_eq!((fence.next_pc, fence.register_write), (0x104, None));
        }
        for (instruction, reason) in [
            (0x0000_0073, FaultReason::EnvironmentCall),
            (0x0010_0073, FaultReason::Breakpoint),
        ] {
            assert_eq!(
                execute(0x100, instruction, &regs),
                Err(Fault {
                    pc: 0x100,
                    reason,
                    address: None
                })
            );
        }
        for instruction in [
            0,
            0x0000_0001,
            0x0420_81b3,
            0x0200_919b,
            0x0010_1173,
            0x3020_0073, // MRET and WFI decode even with privileged=false in 0.3.1.
            0x1050_0073,
            0x0400_9193, // SLLI with reserved imm[6].
        ] {
            assert_eq!(
                execute(0x100, instruction, &regs),
                Err(Fault {
                    pc: 0x100,
                    reason: FaultReason::IllegalInstruction(instruction),
                    address: None,
                })
            );
        }
    }
}
