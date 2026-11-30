.text
.globl workload_main
workload_main:
    li t0, 2
    j 1f
    .balign 32
1:
    addi t0, t0, -1
    beqz t0, 2f
    .rept 5
    nop
    .endr
    j 1b
    # Sequential fetch crosses the line while the backward jump is in flight.
    unimp
2:
    li a0, 0
    ret

.data
    .byte 0
