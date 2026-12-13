use crate::memory::AtomicKind;
use riscv_isa::{Instruction, decode_full};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Class {
    Other,
    Load,
    Store,
    Branch,
    Jal,
    Jalr,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) enum ReturnStackAction {
    None,
    Push,
    Pop,
    PopPush,
}

impl Class {
    pub(crate) fn control(self) -> bool {
        matches!(self, Self::Branch | Self::Jal | Self::Jalr)
    }
}

pub(crate) enum ArithmeticUnit {
    Multiply,
    Divide,
}

pub(crate) struct Decoded {
    pub(crate) word: u32,
    pub(super) operation: Instruction,
    pub(crate) class: Class,
    pub(crate) sources: [Option<usize>; 2],
}

impl serde::Serialize for Decoded {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_u32(self.word)
    }
}

impl<'de> serde::Deserialize<'de> for Decoded {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        u32::deserialize(deserializer).map(Self::new)
    }
}

impl Decoded {
    pub(crate) fn return_stack_action(&self) -> ReturnStackAction {
        use Instruction::{JAL, JALR};
        use ReturnStackAction::*;
        match self.operation {
            JAL { rd: 1 | 5, .. } => Push,
            JALR { rd, rs1, .. } => match (matches!(rd, 1 | 5), matches!(rs1, 1 | 5)) {
                (true, true) if rd != rs1 => PopPush,
                (true, _) => Push,
                (false, true) => Pop,
                _ => None,
            },
            _ => None,
        }
    }

    pub(crate) fn new(word: u32) -> Self {
        use Instruction::*;
        let operation = decode_full(word, &super::isa::TARGET);
        let (class, sources) = match operation {
            MUL { rs1, rs2, .. }
            | MULH { rs1, rs2, .. }
            | MULHSU { rs1, rs2, .. }
            | MULHU { rs1, rs2, .. }
            | MULW { rs1, rs2, .. }
            | DIV { rs1, rs2, .. }
            | DIVU { rs1, rs2, .. }
            | DIVW { rs1, rs2, .. }
            | DIVUW { rs1, rs2, .. }
            | REM { rs1, rs2, .. }
            | REMU { rs1, rs2, .. }
            | REMW { rs1, rs2, .. }
            | REMUW { rs1, rs2, .. }
            | ADD { rs1, rs2, .. }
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
            _ if operation != UNIMP && word & 0x7f == 0x2f => (
                Class::Other,
                [
                    Some(((word >> 15) & 31) as usize),
                    Some(((word >> 20) & 31) as usize),
                ],
            ),
            _ => (Class::Other, [None; 2]),
        };
        Self {
            word,
            operation,
            class,
            sources,
        }
    }

    pub(crate) fn arithmetic_unit(&self) -> Option<ArithmeticUnit> {
        use Instruction::*;
        match self.operation {
            MUL { .. } | MULH { .. } | MULHSU { .. } | MULHU { .. } | MULW { .. } => {
                Some(ArithmeticUnit::Multiply)
            }
            DIV { .. }
            | DIVU { .. }
            | DIVW { .. }
            | DIVUW { .. }
            | REM { .. }
            | REMU { .. }
            | REMW { .. }
            | REMUW { .. } => Some(ArithmeticUnit::Divide),
            _ => None,
        }
    }

    pub(crate) fn atomic_kind(&self) -> Option<AtomicKind> {
        use Instruction::*;
        Some(match self.operation {
            LR_W { .. } | LR_D { .. } => AtomicKind::LoadReserved,
            SC_W { .. } | SC_D { .. } => AtomicKind::StoreConditional,
            AMOSWAP_W { .. } | AMOSWAP_D { .. } => AtomicKind::Swap,
            AMOADD_W { .. } | AMOADD_D { .. } => AtomicKind::Add,
            AMOXOR_W { .. } | AMOXOR_D { .. } => AtomicKind::Xor,
            AMOAND_W { .. } | AMOAND_D { .. } => AtomicKind::And,
            AMOOR_W { .. } | AMOOR_D { .. } => AtomicKind::Or,
            AMOMIN_W { .. } | AMOMIN_D { .. } => AtomicKind::Min,
            AMOMAX_W { .. } | AMOMAX_D { .. } => AtomicKind::Max,
            AMOMINU_W { .. } | AMOMINU_D { .. } => AtomicKind::MinUnsigned,
            AMOMAXU_W { .. } | AMOMAXU_D { .. } => AtomicKind::MaxUnsigned,
            _ => return None,
        })
    }

    pub(crate) fn reads(&self, register: usize) -> bool {
        register != 0 && self.sources.contains(&Some(register))
    }

    pub(crate) fn read(&self, registers: &[u64; 32]) -> [u64; 2] {
        self.sources
            .map(|s| s.filter(|r| *r != 0).map_or(0, |r| registers[r]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn return_stack_hints_follow_both_link_registers_and_coroutines() {
        use ReturnStackAction::*;
        for (word, action) in [
            (0x0000006f, None),
            (0x000000ef, Push),
            (0x000002ef, Push),
            (0x00008067, Pop),
            (0x00028067, Pop),
            (0x000080e7, Push),
            (0x000282e7, Push),
            (0x000082e7, PopPush),
            (0x000280e7, PopPush),
            (0x00030067, None),
        ] {
            assert_eq!(Decoded::new(word).return_stack_action(), action);
        }
    }
}
