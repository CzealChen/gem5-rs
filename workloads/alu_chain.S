.text
.globl workload_main
workload_main:
    li t0, 3
    addi t0, t0, 4
    add t0, t0, t0
    addi a0, t0, -14
    ret

.data
    .byte 0
