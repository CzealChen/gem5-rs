OUTPUT_ARCH(riscv)
ENTRY(_start)
PHDRS { code PT_LOAD FLAGS(5); }
SECTIONS {
    . = payload_entry;
    .text : { *(.text.start) *(.text*) *(.rodata*) } :code
}
