.text
.globl workload_main
workload_main:
    li t0, 4
    li a0, 0
1:
    andi t1, t0, 1
    beq t1, zero, 2f
    addi a0, a0, 1
2:
    addi t0, t0, -1
    bne t0, zero, 1b
    addi a0, a0, -2
    ret

.data
    .byte 0
