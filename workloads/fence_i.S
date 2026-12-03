    .option norvc
    .option norelax
    .text
    .globl workload_main
    .type workload_main, @function
workload_main:
    lla     t0, patch
    jalr    t2, t0, 0
    li      t1, 0x02a00513
    sw      t1, 0(t0)
    .word   0x0000100f
    jalr    t2, t0, 0
    li      t1, 42
    bne     a0, t1, fail
    li      a0, 0
    ret
fail:
    li      a0, 1
    ret
    .size workload_main, . - workload_main
    .data
    .balign 64
patch:
    addi    a0, zero, 1
    jalr    zero, t2, 0
