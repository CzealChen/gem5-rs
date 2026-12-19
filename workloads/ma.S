.section .text.start
.globl _start
_start:
    li s0, 1
    slli s0, s0, 63
    li s1, -1
    li s2, 7
    mul t0, s0, s1
    mulh t1, s0, s1
    mulhsu t2, s0, s1
    mulhu t3, s0, s1
    div t0, s0, s1
    rem t1, s0, s1
    divu t2, s0, s2
    remu t3, s0, s2
    div t0, s0, zero
    rem t1, s0, zero
    divu t2, s0, zero
    remu t3, s0, zero
    li s0, 0x80000000
    divw t0, s0, s1
    remw t1, s0, s1
    mulw t2, s0, s2
    divuw t3, s0, zero
    remuw t4, s0, zero
    divw t5, s0, zero
    remw t6, s0, zero

    la s3, slot
    sd s0, 0(s3)
    lr.w.aq t0, (s3)
    sc.w.rl t1, s2, (s3)
    bnez t1, failed
    sc.w t1, s0, (s3)
    beqz t1, failed
    ld t2, 0(s3)
    bne t2, s2, failed
    addi s4, s3, 8
    lr.d t0, (s3)
    lr.d.aq t0, (s4)
    sc.d t1, s0, (s3)
    beqz t1, failed
    sc.d.rl t1, s0, (s4)
    beqz t1, failed
    lr.d.aq t0, (s4)
    sc.d.rl t1, s0, (s4)
    bnez t1, failed
    addi s5, s3, 4
    lr.d t0, (s3)
    sw s0, 0(s5)
    sc.d t1, zero, (s3)
    beqz t1, failed
    lwu t2, 0(s5)
    bne t2, s0, failed
    lr.w t0, (s3)
    sc.d t1, zero, (s3)
    beqz t1, failed
    lwu t2, 0(s3)
    bne t2, s2, failed
    lr.d t0, (s3)
    sd s1, 0(s4)
    sc.w t1, s2, (s5)
    bnez t1, failed
    lr.d t0, (s3)
    amoadd.w zero, s2, (s5)
    sc.d t1, zero, (s3)
    beqz t1, failed
    lw t2, 0(s5)
    add t3, s2, s2
    bne t2, t3, failed
    sd s0, 0(s3)
    .irp op,swap,add,xor,and,or,min,max,minu,maxu
    amo\op\().w.aqrl t0, s1, (s3)
    lw t1, 0(s3)
    amo\op\().d.aqrl t2, s2, (s3)
    ld t3, 0(s3)
    .endr
    amoadd.d zero, s2, (s3)
    fence rw, rw
    ld t0, 0(s3)
    li a0, 0
    j m5_exit
failed:
    li a0, 0
    li a1, 1
    j m5_fail

.section .data
.balign 16
slot:
    .dword 0, 0
