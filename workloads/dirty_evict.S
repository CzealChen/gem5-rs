.text
.globl workload_main
workload_main:
    li t0, 0x80000800
    li t2, 65
    sb t2, 0(t0)
    li t2, 66
    sb t2, 1024(t0)
    li a0, 0
    ret

.data
    .byte 0
