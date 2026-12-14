.equ MSTATUS_MPRV, 1 << 17
.equ SSTATUS_SUM, 1 << 18
.equ SSTATUS_MXR, 1 << 19
.equ MSTATUS_MPP, 3 << 11
.equ MSTATUS_TVM, 1 << 20
.equ MSTATUS_TW, 1 << 21
.equ MSTATUS_TSR, 1 << 22
.equ MENVCFG_ADUE, 1 << 61
.equ LOAD_ACCESS_FAULT, 5
.equ STORE_ACCESS_FAULT, 7
.equ INSTRUCTION_PAGE_FAULT, 12
.equ LOAD_PAGE_FAULT, 13
.equ USER_VA, 0x10000
.equ USER_PTE, (USER_VA >> 12) * 8
.equ PROBE_VA, 0x9000
.equ PROBE_PTE, (PROBE_VA >> 12) * 8
.equ DATA_A_INITIAL, 0x123
.equ DATA_A_STORED, 0x456
.equ DATA_B_INITIAL, 0x789
.macro pte page, flags
    la t1, \page
    srli t1, t1, 2
    ori t1, t1, \flags
.endm
.macro entry slot, page, flags
    la t0, \slot
    pte \page, \flags
    sd t1, (t0)
.endm
.macro check_ad slot, expected
    ld t0, \slot
    andi t0, t0, 0xc0
    li t4, \expected
    bne t0, t4, fail
.endm
.macro revoke_read bit
    li t3, -1
    li t4, \bit
    csrc sstatus, t4
    ld t3, (s3)
1:
    csrr t0, sepc
    la t1, 1b
    bne t0, t1, fail
    li t0, -1
    bne t3, t0, fail
    csrs sstatus, t4
    ld t3, (s3)
    li t0, DATA_B_INITIAL
    bne t3, t0, fail
.endm
.macro space root, asid
    la t0, \root
    srli t0, t0, 12
    li t1, (8 << 60) | (\asid << 44)
    or t0, t0, t1
    csrw satp, t0
.endm
.section .text.start, "ax"
.globl _start
_start:
    la t0, control_trap
    csrw mtvec, t0
    la t0, leaf_a+PROBE_PTE
    srli t0, t0, 2
    csrw pmpaddr0, t0
    li t0, -1
    csrw pmpaddr1, t0
    li t0, 0x1f19
    csrw pmpcfg0, t0
    li t0, 0xb100
    csrw medeleg, t0
    entry root_a, mid_a, 1
    entry root_b, mid_b, 1
    entry mid_a, leaf_a, 1
    entry mid_b, leaf_b, 1
    entry leaf_a+32, data_a, 7
    entry leaf_b+32, data_b, 7
    entry leaf_a+40, data_b, 0x19
    entry leaf_a+48, code_a, 0x4b
    entry leaf_a+64, data_a, 0x17
    entry leaf_a+PROBE_PTE, data_b, 0x17
    entry leaf_a+USER_PTE, user, 0x1b
    la t0, root_a
    la t1, root_b
    li t2, 0x2000000f
    sd t2, 16(t0)
    sd t2, 16(t1)
    la t0, mid_a
    li t2, 0x20000003
    sd t2, 8(t0)
    li t2, 0x20000403
    sd t2, 16(t0)
    la t0, supervisor
    csrw mepc, t0
    la t0, supervisor_trap
    csrw stvec, t0
    li t0, MSTATUS_MPP
    csrc mstatus, t0
    li t0, MSTATUS_MPRV | (1 << 11) | MSTATUS_TVM | MSTATUS_TW | MSTATUS_TSR
    csrs mstatus, t0
    space root_a, 1
    csrr s10, satp
    la s11, supervisor
    li s6, -1
    mret
supervisor:
    csrr s6, satp
    csrw satp, zero
    sfence.vma
    wfi
    sret
    mret
control_resume:
    li t0, -1
    bne s6, t0, fail
    csrr t0, satp
    bne t0, s10, fail
    li s0, 0x4000
    li s3, 0x5000
    li s4, 0
    la s2, leaf_a
    addi t3, s2, 36
    lr.w t5, (t3)
    ld t0, (s0)
    sc.w t2, t5, (t3)
    beqz t2, fail
    li t1, DATA_A_INITIAL
    bne t0, t1, fail
    check_ad 32(s2), 0x40
    addi t3, s2, 32
    lr.d t5, (t3)
    li t0, DATA_A_STORED
    sd t0, (s0)
    sc.d t2, t5, (t3)
    beqz t2, fail
    check_ad 32(s2), 0xc0
    la t4, data_a
    addi t3, t4, 4
    lr.w t5, (t3)
    sw zero, (t4)
    sc.w t2, t5, (t3)
    bnez t2, fail
    ld t0, (s0)
    bnez t0, fail
    li t0, DATA_A_STORED
    sd t0, (s0)
    lr.d t1, (s0)
    addi t5, t1, 1
    sc.d t2, t5, (t4)
    bnez t2, 1f
    mv t1, t5
1:
    ld t2, (s0)
    bne t2, t1, fail
    lr.d t1, (s0)
    xori t5, t1, 1
    sd t5, (t4)
    sc.d t2, t1, (s0)
    beqz t2, fail
    ld t2, (s0)
    bne t2, t5, fail
    li t1, DATA_A_STORED
    sd t1, (s0)
    li s7, LOAD_PAGE_FAULT
    mv s8, s3
    ld t0, (s3)
    li t0, SSTATUS_SUM
    csrs sstatus, t0
    ld t0, (s3)
    li t0, SSTATUS_MXR
    csrs sstatus, t0
    ld t0, (s3)
    li t1, DATA_B_INITIAL
    bne t0, t1, fail
    revoke_read SSTATUS_MXR
    revoke_read SSTATUS_SUM
    li s7, INSTRUCTION_PAGE_FAULT
    li s8, USER_VA
    jalr ra, (s8)
    check_ad USER_PTE(s2), 0
    li s7, LOAD_PAGE_FAULT
    li t0, 0x200000
    lwu t0, (t0)
    la t1, _start
    lwu t1, (t1)
    bne t0, t1, fail
    li s8, 0x400000
    ld t0, (s8)
    li s8, 0x4000000000
    ld t0, (s8)
    li s7, 15
    li s8, 0x7000
    sd zero, (s8)
    space root_b, 2
    ld t0, (s0)
    li t1, DATA_B_INITIAL
    bne t0, t1, fail
    la t3, leaf_b
    check_ad 32(t3), 0x40
    sc.d t2, zero, (s0)
    beqz t2, fail
    ld t0, (s0)
    bne t0, t1, fail
    check_ad 32(t3), 0xc0
    entry leaf_b+32, data_a, 7
    li t0, 2
    sfence.vma s0, t0
    ld t0, (s0)
    li t1, DATA_A_STORED
    bne t0, t1, fail
    space root_a, 1
    entry leaf_a+32, data_a, 3
    li t0, 1
    sfence.vma s0, t0
    li s7, 15
    mv s8, s0
    li t2, -1
    sc.d t2, zero, (s0)
    amoadd.d t2, t2, (s0)
    sd zero, (s0)
    li t0, -1
    bne t2, t0, fail
    check_ad 32(s2), 0
    ld t0, (s0)
    li t1, DATA_A_STORED
    bne t0, t1, fail
    amoadd.d t2, t2, (s0)
    check_ad 32(s2), 0x40
    li s9, 0x6000
    jalr ra, (s9)
    li t1, 11
    bne t0, t1, fail
    entry leaf_a+48, code_b, 0x4b
    li t0, 1
    sfence.vma s9, t0
    jalr ra, (s9)
    li t1, DATA_A_STORED + 1
    bne t0, t1, fail
    pte code_a, 0x4b
    li t0, 1
    jalr ra, 16(s9)
    li t1, 33
    bne t0, t1, fail
    entry leaf_a+48, code_a, 0x43
    li t0, 1
    sfence.vma s9, t0
    li s7, INSTRUCTION_PAGE_FAULT
    mv s8, s9
    jalr ra, (s9)
    li t0, USER_VA
    csrw sepc, t0
    li t0, 1 << 8
    csrc sstatus, t0
    sret
supervisor_trap:
    csrr t0, scause
    li t1, 8
    beq t0, t1, from_user
    bne t0, s7, fail
    csrr t0, stval
    bne t0, s8, fail
    csrr t0, sepc
    li t1, INSTRUCTION_PAGE_FAULT
    bne s7, t1, 1f
    bne t0, s8, fail
    mv t0, ra
    j 2f
1:
    addi t0, t0, 4
2:
    csrw sepc, t0
    addi s4, s4, 1
    sret
from_user:
    li t0, 14
    bne s4, t0, fail
    check_ad USER_PTE(s2), 0x40
    li a1, 0
    ecall
fail:
    li a1, 1
    ecall
    j .
control_trap:
    csrr t0, mcause
    li t1, 2
    bne t0, t1, machine_fail
    csrr t0, mepc
    bne t0, s11, machine_fail
    lwu t1, (s11)
    csrr t0, mtval
    bne t0, t1, machine_fail
    csrr t0, mstatus
    li t1, MSTATUS_MPP
    and t0, t0, t1
    li t1, 1 << 11
    bne t0, t1, machine_fail
    addi s11, s11, 4
    csrw mepc, s11
    la t0, control_resume
    bne s11, t0, 1f
    li t0, MSTATUS_TVM | MSTATUS_TW | MSTATUS_TSR
    csrc mstatus, t0
    la t0, machine_trap
    csrw mtvec, t0
1:
    mret
machine_trap:
    csrr t0, mcause
    li t1, 9
    bne t0, t1, machine_fail
    bnez a1, machine_fail
    la t0, mprv_trap
    csrw mtvec, t0
    li t0, MSTATUS_MPP
    csrc mstatus, t0
    li t0, MSTATUS_MPRV
    csrs mstatus, t0
    ld s5, (s3)
    li t1, DATA_B_INITIAL
    bne s5, t1, machine_fail
    li t0, 0x8000
    sd s5, (t0)
mprv_denied:
    ld s5, (s0)
    j machine_fail
mprv_trap:
    csrr t0, mstatus
    li t1, MSTATUS_MPRV | MSTATUS_MPP
    and t0, t0, t1
    bne t0, t1, machine_fail
    csrr t0, mcause
    li t1, LOAD_PAGE_FAULT
    bne t0, t1, machine_fail
    csrr t0, mtval
    bne t0, s0, machine_fail
    csrr t0, mepc
    la t1, mprv_denied
    bne t0, t1, machine_fail
    li t1, DATA_B_INITIAL
    bne s5, t1, machine_fail
    la t0, data_a
    ld t1, (t0)
    bne t1, s5, machine_fail
    check_ad 64(s2), 0xc0
    la t0, mprv_resume
    csrw mepc, t0
    mret
mprv_resume:
    ld t1, (s3)
    bne t1, s5, machine_fail
    li t0, MSTATUS_MPRV
    csrc mstatus, t0
    la t0, pte_trap
    csrw mtvec, t0
    li s8, PROBE_VA
    ld s10, PROBE_PTE(s2)
    li s6, -1
    li s7, LOAD_PAGE_FAULT
    la s9, pte_load
    li t0, MENVCFG_ADUE
    csrc menvcfg, t0
    sfence.vma s8, zero
    li t0, MSTATUS_MPRV
    csrs mstatus, t0
pte_load:
    ld s6, (s8)
    bne s6, s5, machine_fail
    li t0, STORE_ACCESS_FAULT
    bne s7, t0, machine_fail
    la s9, pte_store
pte_store:
    sd zero, (s8)
    bnez s7, machine_fail
    li t0, MSTATUS_MPRV
    csrc mstatus, t0
    ld t1, PROBE_PTE(s2)
    bne t1, s10, machine_fail
    la t0, data_b
    ld t1, (t0)
    bnez t1, machine_fail
    li a0, 0
    j m5_exit
pte_trap:
    csrr t0, mcause
    bne t0, s7, machine_fail
    csrr t0, mepc
    bne t0, s9, machine_fail
    csrr t0, mtval
    bne t0, s8, machine_fail
    ld t0, PROBE_PTE(s2)
    bne t0, s10, machine_fail
    la t0, data_b
    ld t1, (t0)
    bne t1, s5, machine_fail
    li t0, STORE_ACCESS_FAULT
    beq s7, t0, repair_dirty
    li t0, -1
    bne s6, t0, machine_fail
    li t0, LOAD_ACCESS_FAULT
    beq s7, t0, repair_accessed
    li s7, LOAD_ACCESS_FAULT
    li t0, MENVCFG_ADUE
    csrs menvcfg, t0
    j retry_pte
repair_accessed:
    ori s10, s10, 0x40
    li s7, STORE_ACCESS_FAULT
    j update_pte
repair_dirty:
    ori s10, s10, 0x80
    li s7, 0
update_pte:
    sd s10, PROBE_PTE(s2)
retry_pte:
    sfence.vma s8, zero
    mret
machine_fail:
    li a1, 1
    li a0, 0
    j m5_fail
.balign 4096
user:
    li s7, LOAD_PAGE_FAULT
    mv s8, s0
    ld t0, (s0)
    ecall
    j .
.macro remap_code remapped
.balign 16
    sd t1, 48(s2)
    sfence.vma s9, t0
    li t0, \remapped
    ret
.endm
.balign 4096
code_a:
    li t0, 11
    ret
    remap_code 33
.balign 4096
code_b:
    li t0, 1
    ld t1, (s0)
    add t0, t0, t1
    ret
    remap_code -1
.section .data
.balign 4096
data_a: .dword DATA_A_INITIAL
.balign 4096
data_b: .dword DATA_B_INITIAL
.section .bss
.balign 4096
root_a: .space 4096
root_b: .space 4096
mid_a: .space 4096
mid_b: .space 4096
leaf_a: .space 4096
leaf_b: .space 4096
