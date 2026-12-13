.section .text.start, "ax"
.globl _start
_start:
    csrw sie, zero
    la t0, trap
    csrw stvec, t0
    li s0, SHARED
    li s1, MMIO
    li s2, PLIC
    li s3, 0x1122334455667788
    sd s3, 0(s0)
    sd zero, 64(s0)
    li t0, 1
    sw t0, (IRQ * 4)(s2)
    li t1, PLIC + 0x2080
    li t0, 1 << IRQ
    sw t0, 0(t1)
    li s4, PLIC + 0x201000
    sw zero, 0(s4)
    sd s0, DMA_SOURCE(s1)
    addi t0, s0, 64
    sd t0, DMA_DESTINATION(s1)
    li t0, 8
    sd t0, DMA_LENGTH(s1)
    fence iorw, iorw
    li t0, DMA_START
    sd t0, DMA_COMMAND(s1)
    li t0, 512
    csrs sie, t0
    csrsi sstatus, 2
wait:
    wfi
    j wait
.balign 4
trap:
    csrr t0, scause
    li t1, 0x8000000000000009
    bne t0, t1, fail
    lw t0, 4(s4)
    li t1, IRQ
    bne t0, t1, fail
    ld t0, DMA_STATUS(s1)
    li t1, DMA_DONE
    bne t0, t1, fail
    fence iorw, iorw
    ld t0, 64(s0)
    bne t0, s3, fail
    li t0, DMA_ACKNOWLEDGE
    sd t0, DMA_COMMAND(s1)
    fence iorw, iorw
    li t0, IRQ
    sw t0, 4(s4)
    lw t0, 4(s4)
    bnez t0, fail
    li t0, 0x5555
    j finish
fail:
    li t0, 0x3333
finish:
    li t1, FINISHER
    sw t0, 0(t1)
    j .
