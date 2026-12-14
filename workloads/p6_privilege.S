.section .text.start
.globl _start
_start:
    csrr s3, mstatus
    li t0, -1
    csrw mstatus, t0
    csrr t1, mstatus
    csrr t1, sstatus
    csrw mstatus, zero
    csrr t1, mstatus
    csrw sstatus, t0
    csrr t1, sstatus
    csrr t1, mstatus
    li t0, 0x2000
    csrw sstatus, t0
    csrr t1, mstatus
    li t0, 0x4000
    csrw mstatus, t0
    csrr t1, sstatus
    csrw sstatus, zero
    csrr t1, mstatus
    csrw mstatus, s3
    csrr t1, mvendorid
    csrr t1, marchid
    csrr t1, mimpid
    csrr t1, mhartid
    csrr t1, mconfigptr
    li t0, -1
    csrw misa, t0
    csrr t1, misa
    csrw pmpaddr15, t0
    csrr t1, pmpaddr15
    csrw medeleg, t0
    csrr t1, medeleg
    csrw medeleg, zero
    csrw menvcfg, t0
    csrr t1, menvcfg
    csrw senvcfg, t0
    csrr t1, senvcfg
    li t0, 0x8000000000000123
    csrw satp, t0
    csrr t1, satp
    bnez t1, failed
    li t0, -1
    csrw mcountinhibit, t0
    csrr t1, mcountinhibit
    li t2, 5
    bne t1, t2, failed
    csrw mcountinhibit, zero
    rdcycle s6
    rdtime s7
    csrsi mcountinhibit, 1
    rdcycle t0
    rdcycle t1
    bne t0, t1, failed
    li t0, 37
    csrw mcycle, t0
    rdcycle t1
    bne t0, t1, failed
    csrci mcountinhibit, 1
    li t2, 10000
    rdcycle t1
    bgeu t0, t1, failed
    csrrw t3, mcycle, t2
    rdcycle t4
    bltu t4, t2, failed
    li t0, -2
    csrw minstret, t0
    rdinstret t1
    bne t0, t1, failed
    rdinstret t1
    bnez t1, failed
    csrsi mcountinhibit, 4
    rdinstret t0
    li t1, 3
    bne t0, t1, failed
    rdinstret t1
    bne t0, t1, failed
    li t2, 37
    csrrw t3, minstret, t2
    bne t3, t0, failed
    csrci mcountinhibit, 4
    rdinstret t1
    bne t1, t2, failed
    la t0, irq_before_fetch
    csrw mtvec, t0
    li t0, 0x1808
    csrc mstatus, t0
    li t0, 2
    csrw mie, t0
    csrw mip, t0
    csrw mepc, zero
    rdinstret t2
    mret
irq_before_fetch:
    rdinstret t3
    sub t3, t3, t2
    li t2, 2
    bne t3, t2, failed
    csrr t0, mcause
    li t1, 0x8000000000000001
    bne t0, t1, failed
    csrw mip, zero
    csrw mie, zero
    li t0, -1
    li t2, 7
    csrw mcounteren, t0
    csrr t1, mcounteren
    bne t1, t2, failed
    csrw scounteren, t0
    csrr t1, scounteren
    bne t1, t2, failed
    la t0, machine_trap
    csrw mtvec, t0
    la t0, supervisor_vectors
    ori t0, t0, 1
    csrw stvec, t0
    li t0, 0x222
    csrw mideleg, t0
    csrw mip, t0
    la s0, protected
    srli t0, s0, 2
    csrw pmpaddr0, t0
    li t0, -1
    csrw pmpaddr1, t0
    li t0, 0x1f11
    csrw pmpcfg0, t0
    li t0, 0x1c9
    csrw medeleg, t0
    csrci mcounteren, 4
    li t0, 0x1800
    csrc mstatus, t0
    li t0, 0x800
    csrs mstatus, t0
    la t0, supervisor
    csrw mepc, t0
    mret
supervisor:
    beq zero, zero, supervisor_path
    csrw sscratch, s0
supervisor_path:
    li s8, -1
supervisor_counter:
    rdinstret s8
    li t0, -1
    bne s8, t0, failed
    rdinstret t0
    csrci scounteren, 2
    la t0, user
    csrw sepc, t0
    li s11, 0
    csrr t0, sip
    csrw sie, t0
    sret
user:
    li t0, 0x915
    bne s11, t0, failed
    li s1, 0
user_time:
    rdtime s8
    li t0, 1
    bne s1, t0, failed
    rdtime t1
    bgeu s7, t1, failed
    li s1, 0
    li s9, 0
    csrrs s8, instret, s9
    li t0, 1
    bne s1, t0, failed
    li t0, -1
    bne s8, t0, failed
    rdcycle t0
    rdinstret t0
    rdinstret t1
    sub t1, t1, t0
    li t0, 1
    bne t1, t0, failed
    li s1, 0
    li s2, 0
    .word 0xabcd0001
    li t0, 1
    bne s1, t0, failed
    bne s6, t0, failed
    li s1, 0
    beq zero, zero, user_path
    csrw sscratch, s0
user_path:
    csrr t0, mstatus
    li t0, 42
    sd t0, 0(s0)
    li s5, -1
    amoadd.w.aqrl s5, s5, (s0)
    sc.w.rl s5, s5, (s0)
    la s3, writable
    addi s4, s3, 1
    amoadd.w s5, s5, (s4)
    addi s4, s0, 1
    sd s5, 0(s4)
    sc.d s5, s5, (s4)
    li t0, -1
    bne s5, t0, failed
    ld t0, 0(s3)
    bnez t0, failed
    ecall
    li t0, 8
    bne s1, t0, failed
    li t0, 1
    bne s2, t0, failed
    lw t1, 0(s0)
    bnez t1, failed
    lw t1, 4(s0)
    bnez t1, failed
    li s10, 3
    la s4, breakpoint
breakpoint:
    ebreak
    li s10, 0
    la s4, unaligned_jump
    addi s4, s4, 2
unaligned_jump:
    jalr s8, 1(s4)
    li t0, -1
    bne s8, t0, failed
    li t0, 10
    bne s1, t0, failed
    li a0, 0
    j m5_exit
.balign 64
supervisor_vectors:
    j supervisor_trap
    jal t2, supervisor_irq
    .org supervisor_vectors + 5 * 4
    jal t2, supervisor_irq
    .org supervisor_vectors + 9 * 4
    jal t2, supervisor_irq
supervisor_irq:
    csrr t0, scause
    bgez t0, failed
    andi t0, t0, 15
    la t1, supervisor_vectors
    addi t1, t1, 4
    sub t2, t2, t1
    srli t2, t2, 2
    bne t2, t0, failed
    csrr t1, sepc
    la t2, user
    bne t1, t2, failed
    csrr t1, stval
    bnez t1, failed
    csrr t1, sstatus
    andi t1, t1, 0x102
    bnez t1, failed
    slli s11, s11, 4
    or s11, s11, t0
    li t1, 1
    sll t1, t1, t0
    csrc sie, t1
    sret
supervisor_trap:
    csrr t3, scause
    beqz t3, control_fault
    li t0, 3
    beq t3, t0, control_fault
    li t0, 2
    beq t3, t0, illegal
    li t0, 7
    beq t3, t0, denied
    li t0, 6
    beq t3, t0, misaligned
    li t0, 8
    bne t3, t0, failed
    csrr t0, sscratch
    bnez t0, failed
    ecall
    j resume_user
illegal:
    csrr s6, stval
    bnez s1, failed
    csrr t0, sepc
    la t1, user_time
    bne t0, t1, resume_user
    csrsi scounteren, 2
    j resume_user
control_fault:
    bne t3, s10, failed
    j check_address
denied:
    li t0, 1
    bltu s1, t0, failed
    li t0, 3
    bltu t0, s1, failed
    csrr t0, stval
    bne t0, s0, failed
    j resume_user
misaligned:
    li t0, 4
    bltu s1, t0, failed
    li t0, 6
    bltu t0, s1, failed
check_address:
    csrr t0, stval
    bne t0, s4, failed
resume_user:
    addi s1, s1, 1
    csrr t0, sepc
    addi t0, t0, 4
    csrw sepc, t0
    sret
machine_trap:
    csrr t0, mcause
    csrr t2, mepc
    li t1, 2
    beq t0, t1, counter_denied
    li t1, 9
    bne t0, t1, failed
    addi s2, s2, 1
    j resume_machine
counter_denied:
    la t1, supervisor_counter
    bne t2, t1, failed
    csrsi mcounteren, 4
    csrsi medeleg, 4
resume_machine:
    addi t2, t2, 4
    csrw mepc, t2
    mret
failed:
    li a0, 0
    li a1, 1
    j m5_fail

.section .data
.balign 8
protected:
    .dword 0
writable:
    .dword 0
