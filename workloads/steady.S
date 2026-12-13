.text
.globl workload_main
.equ iterations, 321

.macro begin_loop name
    li t0, iterations
    .balign 32
\name:
.endm

.macro end_loop name
    addi t0, t0, -1
    bnez t0, \name
.endm

workload_main:
    li a0, 0
    li a1, 0
    li a2, 0
    li a3, 0
    li a4, 0
    li a5, 0
    lla t1, sample

    begin_loop chain
    .rept 6
    addi a0, a0, 1
    .endr
    end_loop chain

    begin_loop independent
    addi a0, a0, 1
    addi a1, a1, 1
    addi a2, a2, 1
    addi a3, a3, 1
    addi a4, a4, 1
    addi a5, a5, 1
    end_loop independent

    begin_loop immediate
    ld t2, 0(t1)
    add a0, a0, t2
    addi a1, a1, 1
    addi a2, a2, 1
    addi a3, a3, 1
    addi a4, a4, 1
    end_loop immediate

    begin_loop delayed
    ld t2, 0(t1)
    addi a1, a1, 1
    addi a2, a2, 1
    addi a3, a3, 1
    addi a4, a4, 1
    add a0, a0, t2
    end_loop delayed

    begin_loop taken
    beq t0, t0, 1f
    j failed
1:
    addi a0, a0, 1
    addi a1, a1, 1
    addi a2, a2, 1
    addi a3, a3, 1
    addi a4, a4, 1
    end_loop taken

    add a0, a0, a1
    add a0, a0, a2
    add a0, a0, a3
    add a0, a0, a4
    add a0, a0, a5
    li t0, iterations * (6 + 6 + 7 + 7 + 5)
    sub a0, a0, t0
    ret
failed:
    li a0, 1
    ret

.data
.balign 32
sample:
    .dword 3
