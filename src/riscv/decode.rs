use riscv_isa::{Instruction, Target, Xlen, decode_full};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Class {
    Other,
    Load,
    Store,
    Branch,
    Jal,
    Jalr,
}

impl Class {
    pub(crate) fn control(self) -> bool {
        matches!(self, Self::Branch | Self::Jal | Self::Jalr)
    }
}

pub(crate) struct Decoded {
    pub(crate) word: u32,
    pub(super) operation: Instruction,
    pub(crate) class: Class,
    pub(crate) sources: [Option<usize>; 2],
}

impl Decoded {
    pub(crate) fn new(word: u32) -> Self {
        use Instruction::*;
        let operation = decode_full(
            word,
            &Target {
                xlen: Xlen::Rv64,
                zifencei: true,
                ..Target::default()
            },
        );
        let (class, sources) = match operation {
            ADD { rs1, rs2, .. }
            | SUB { rs1, rs2, .. }
            | SLL { rs1, rs2, .. }
            | SLT { rs1, rs2, .. }
            | SLTU { rs1, rs2, .. }
            | XOR { rs1, rs2, .. }
            | SRL { rs1, rs2, .. }
            | SRA { rs1, rs2, .. }
            | OR { rs1, rs2, .. }
            | AND { rs1, rs2, .. }
            | ADDW { rs1, rs2, .. }
            | SUBW { rs1, rs2, .. }
            | SLLW { rs1, rs2, .. }
            | SRLW { rs1, rs2, .. }
            | SRAW { rs1, rs2, .. } => (Class::Other, [Some(rs1 as usize), Some(rs2 as usize)]),
            ADDI { rs1, .. }
            | SLTI { rs1, .. }
            | SLTIU { rs1, .. }
            | XORI { rs1, .. }
            | ORI { rs1, .. }
            | ANDI { rs1, .. }
            | ADDIW { rs1, .. }
            | SLLI { rs1, .. }
            | SRLI { rs1, .. }
            | SRAI { rs1, .. }
            | SLLIW { rs1, .. }
            | SRLIW { rs1, .. }
            | SRAIW { rs1, .. } => (Class::Other, [Some(rs1 as usize), None]),
            LB { rs1, .. }
            | LH { rs1, .. }
            | LW { rs1, .. }
            | LD { rs1, .. }
            | LBU { rs1, .. }
            | LHU { rs1, .. }
            | LWU { rs1, .. } => (Class::Load, [Some(rs1 as usize), None]),
            SB { rs1, rs2, .. }
            | SH { rs1, rs2, .. }
            | SW { rs1, rs2, .. }
            | SD { rs1, rs2, .. } => (Class::Store, [Some(rs1 as usize), Some(rs2 as usize)]),
            BEQ { rs1, rs2, .. }
            | BNE { rs1, rs2, .. }
            | BLT { rs1, rs2, .. }
            | BGE { rs1, rs2, .. }
            | BLTU { rs1, rs2, .. }
            | BGEU { rs1, rs2, .. } => (Class::Branch, [Some(rs1 as usize), Some(rs2 as usize)]),
            JALR { rs1, .. } => (Class::Jalr, [Some(rs1 as usize), None]),
            JAL { .. } => (Class::Jal, [None; 2]),
            _ => (Class::Other, [None; 2]),
        };
        Self {
            word,
            operation,
            class,
            sources,
        }
    }

    pub(crate) fn reads(&self, register: usize) -> bool {
        register != 0 && self.sources.contains(&Some(register))
    }

    pub(crate) fn read(&self, registers: &[u64; 32]) -> [u64; 2] {
        self.sources
            .map(|s| s.filter(|r| *r != 0).map_or(0, |r| registers[r]))
    }
}
