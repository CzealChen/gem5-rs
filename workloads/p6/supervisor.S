.section .text.start, "ax"
.globl _start
_start:
    csrw sie, zero
    la t0, trap
    csrw stvec, t0
    li a7, 0x10
    li a6, 0
    ecall
    bnez a0, fail
    li t0, 0x02000000
    bltu a1, t0, fail
    li a6, 1
    ecall
    bnez a0, fail
    li t0, 1
    bne a1, t0, fail
    li a6, 3
    li a0, 0x54494d45
    ecall
    bnez a0, fail
    beqz a1, fail
    li a0, 0x53525354
    ecall
    bnez a0, fail
    beqz a1, fail
    li a0, 0x4442434e
    ecall
    bnez a0, fail
    beqz a1, fail
    la s1, base_ok
    call puts
    li s0, 0
    rdtime a0
    li t0, 5000
    add a0, a0, t0
    li a7, 0x54494d45
    li a6, 0
    ecall
    bnez a0, fail
    li t0, 32
    csrs sie, t0
    csrsi sstatus, 2
wait_timer:
    bnez s0, done
    wfi
    j wait_timer
.balign 4
trap:
    csrr t0, scause
    li t1, 0x8000000000000005
    bne t0, t1, fail
    li a7, 0x54494d45
    li a6, 0
    li a0, -1
    ecall
    bnez a0, fail
    li s0, 1
    sret
done:
    la s1, pass
    call puts
    li a1, 0
    j poweroff
fail:
    csrw sie, zero
    la s1, failure
    call puts
    li a1, 1
poweroff:
    li a0, 0
    li a7, 0x53525354
    li a6, 0
    ecall
    j .
puts:
    lbu a0, (s1)
    beqz a0, 1f
    li a7, 0x4442434e
    li a6, 2
    ecall
    addi s1, s1, 1
    j puts
1:  ret
.section .rodata
base_ok: .asciz "P6-SBI: BASE OK\n"
pass:    .asciz "P6-SBI: TIMER RETURN PASS\n"
failure: .asciz "P6-SBI: FAIL\n"
