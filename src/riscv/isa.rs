use riscv_isa::Target;
use std::sync::LazyLock;

pub const ISA: &str = include_str!("../../workloads/linux/isa").trim_ascii_end();

pub(super) static TARGET: LazyLock<Target> = LazyLock::new(|| {
    let decoder_isa = ISA
        .split('_')
        .filter(|extension| *extension != "zicntr")
        .collect::<Vec<_>>()
        .join("_");
    decoder_isa
        .parse()
        .expect("supported RISC-V decoder target")
});

pub(crate) fn misa() -> u64 {
    let extensions = ISA[4..].split('_').next().expect("base ISA");
    extensions
        .bytes()
        .chain(*b"su")
        .fold(2 << 62, |bits, extension| bits | 1 << (extension - b'a'))
}
