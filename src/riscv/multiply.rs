use riscv_isa::Instruction;

fn signed_div(lhs: i64, rhs: i64) -> i64 {
    if rhs == 0 { -1 } else { lhs.wrapping_div(rhs) }
}

fn signed_rem(lhs: i64, rhs: i64) -> i64 {
    if rhs == 0 { lhs } else { lhs.wrapping_rem(rhs) }
}

pub(super) fn execute(operation: Instruction, lhs: u64, rhs: u64) -> Option<(u32, u64)> {
    use Instruction::*;
    let word = |low: u32| low as i32 as i64 as u64;
    let signed_lhs = i128::from(lhs as i64);
    let signed_rhs = i128::from(rhs as i64);
    let (lw, rw) = (lhs as u32, rhs as u32);
    Some(match operation {
        MUL { rd, .. } => (rd, lhs.wrapping_mul(rhs)),
        MULH { rd, .. } => (rd, ((signed_lhs * signed_rhs) >> 64) as u64),
        MULHSU { rd, .. } => (rd, ((signed_lhs * i128::from(rhs)) >> 64) as u64),
        MULHU { rd, .. } => (rd, ((u128::from(lhs) * u128::from(rhs)) >> 64) as u64),
        DIV { rd, .. } => (rd, signed_div(lhs as i64, rhs as i64) as u64),
        DIVU { rd, .. } => (rd, lhs.checked_div(rhs).unwrap_or(u64::MAX)),
        REM { rd, .. } => (rd, signed_rem(lhs as i64, rhs as i64) as u64),
        REMU { rd, .. } => (rd, lhs.checked_rem(rhs).unwrap_or(lhs)),
        MULW { rd, .. } => (rd, word(lw.wrapping_mul(rw))),
        DIVW { rd, .. } => (
            rd,
            word(signed_div(word(lw) as i64, word(rw) as i64) as u32),
        ),
        DIVUW { rd, .. } => (rd, word(lw.checked_div(rw).unwrap_or(u32::MAX))),
        REMW { rd, .. } => (
            rd,
            word(signed_rem(word(lw) as i64, word(rw) as i64) as u32),
        ),
        REMUW { rd, .. } => (rd, word(lw.checked_rem(rw).unwrap_or(lw))),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use riscv_isa::{Target, decode_full};

    #[test]
    fn rv64m_results_and_destination() {
        let target: Target = "rv64im".parse().unwrap();
        let cases: &[(u32, u32, u64, u64, u64)] = &[
            (0x33, 0, u64::MAX, 3, u64::MAX - 2),
            (0x33, 1, i64::MIN as u64, u64::MAX, 0),
            (0x33, 1, i64::MIN as u64, 2, u64::MAX),
            (0x33, 2, i64::MIN as u64, u64::MAX, i64::MIN as u64),
            (0x33, 3, u64::MAX, u64::MAX, u64::MAX - 1),
            (0x33, 4, (-17_i64) as u64, 5, (-3_i64) as u64),
            (0x33, 4, i64::MIN as u64, u64::MAX, i64::MIN as u64),
            (0x33, 4, 17, 0, u64::MAX),
            (0x33, 5, u64::MAX, 3, u64::MAX / 3),
            (0x33, 5, 17, 0, u64::MAX),
            (0x33, 6, (-17_i64) as u64, 5, (-2_i64) as u64),
            (0x33, 6, i64::MIN as u64, u64::MAX, 0),
            (0x33, 6, 17, 0, 17),
            (0x33, 7, 17, 5, 2),
            (0x33, 7, 17, 0, 17),
            (0x3b, 0, 0x10000, 0x8000, 0xffff_ffff_8000_0000),
            (0x3b, 4, 0x8000_0000, 0xffff_ffff, 0xffff_ffff_8000_0000),
            (0x3b, 4, 0xffff_ffef, 5, (-3_i64) as u64),
            (0x3b, 4, 17, 1 << 32, u64::MAX),
            (0x3b, 5, 0xffff_ffff, 1, u64::MAX),
            (0x3b, 5, 17, 1 << 32, u64::MAX),
            (0x3b, 6, 0xffff_ffef, 5, (-2_i64) as u64),
            (0x3b, 6, 0x8000_0000, 0xffff_ffff, 0),
            (0x3b, 6, 0x8000_0000, 1 << 32, 0xffff_ffff_8000_0000),
            (0x3b, 7, 0xffff_ffff, 8, 7),
            (0x3b, 7, 0x8000_0000, 0, 0xffff_ffff_8000_0000),
        ];
        for &(opcode, funct3, lhs, rhs, expected) in cases {
            let word = (1 << 25) | (2 << 20) | (1 << 15) | (funct3 << 12) | (3 << 7) | opcode;
            let operation = decode_full(word, &target);
            assert_eq!(
                execute(operation, lhs, rhs),
                Some((3, expected)),
                "{word:#x}"
            );
        }
        assert_eq!(execute(decode_full(0x33, &target), 1, 1), None);
    }
}
