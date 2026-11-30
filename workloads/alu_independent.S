.text
.globl workload_main
workload_main:
    li t0, 3
    li t1, 4
    li t2, 7
    add a0, t0, t1
    sub a0, a0, t2
    ret

.data
    .byte 0
