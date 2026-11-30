.text
.globl workload_main
workload_main:
    addi t0, sp, -8
    li t1, 9
    sd t1, 0(t0)
    ld t2, 0(t0)
    add a0, t2, t2
    addi a0, a0, -18
    ret

.data
    .byte 0
