#include <stdint.h>

static volatile uint64_t interrupts;
static volatile uint64_t bad_interrupt;

static volatile uint64_t *reg(unsigned offset)
{
    return (volatile uint64_t *)(uintptr_t)(DMA_BASE + offset);
}

static void sync(void)
{
    asm volatile("fence rw,rw" ::: "memory");
}

static void start(uintptr_t source, uintptr_t destination, uint64_t length)
{
    *reg(DMA_SOURCE) = source;
    *reg(DMA_DESTINATION) = destination;
    *reg(DMA_LENGTH) = length;
    sync();
    *reg(DMA_COMMAND) = DMA_START;
}

static uint64_t wait_for_copy(void)
{
    uint64_t status;
    do {
        status = *reg(DMA_STATUS);
    } while (status == DMA_BUSY);
    sync();
    return status;
}

__attribute__((interrupt("machine"), aligned(4)))
static void handler(void)
{
    uint64_t cause;
    asm volatile("csrr %0, mcause" : "=r"(cause));
    if (cause != ((UINT64_C(1) << 63) | 11) || *reg(DMA_STATUS) != DMA_DONE)
        bad_interrupt = 1;
    *reg(DMA_COMMAND) = DMA_ACKNOWLEDGE;
    ++interrupts;
}

int workload_main(void)
{
    volatile uint8_t *source = (volatile uint8_t *)(uintptr_t)(SHARED_BASE + 0x83);
    volatile uint8_t *destination = (volatile uint8_t *)(uintptr_t)(SHARED_BASE + 0x203);
    volatile uint64_t *scratch = (volatile uint64_t *)(uintptr_t)SCRATCH_BASE;
    const unsigned length = 139;

    for (unsigned index = 0; index < length; ++index) {
        source[index] = (uint8_t)(3 * index + 1);
        destination[index] = 0;
    }
    destination[-1] = 0xfe;
    destination[length] = 0xfd;
    start((uintptr_t)source, (uintptr_t)destination, length);
    for (unsigned index = 0; index < 20; ++index)
        *scratch = *scratch + 1;
    if (wait_for_copy() != DMA_DONE || *scratch != 20)
        return 1;
    if (*reg(DMA_RANGE_COUNT) != 1 || *reg(DMA_RANGE_OFFSET) != 0 ||
        *reg(DMA_RANGE_LENGTH) != length)
        return 2;
    for (unsigned index = 0; index < length; ++index) {
        if (source[index] != (uint8_t)(3 * index + 1) || source[index] != destination[index])
            return 3;
    }
    if (destination[-1] != 0xfe || destination[length] != 0xfd)
        return 4;
    *reg(DMA_COMMAND) = DMA_ACKNOWLEDGE;

    start((uintptr_t)source, (uintptr_t)source + 1, 8);
    if (wait_for_copy() != DMA_FAILED || *reg(DMA_RANGE_COUNT) != 0 || source[1] != 4)
        return 5;
    *reg(DMA_COMMAND) = DMA_ACKNOWLEDGE;

    volatile uint64_t *reserved = (volatile uint64_t *)(uintptr_t)(SHARED_BASE + 0x300);
    volatile uint64_t *replacement = (volatile uint64_t *)(uintptr_t)(SHARED_BASE + 0x380);
    *reserved = 0x6543;
    *replacement = 0x1234;
    uint64_t old, rejected, unwanted = 0x9999;
    asm volatile("lr.d %0, (%1)" : "=&r"(old) : "r"(reserved) : "memory");
    start((uintptr_t)replacement, (uintptr_t)reserved, sizeof(*reserved));
    if (wait_for_copy() != DMA_DONE)
        return 6;
    asm volatile("sc.d %0, %2, (%1)" : "=&r"(rejected) : "r"(reserved), "r"(unwanted) : "memory");
    if (old != 0x6543 || rejected != 1 || *reserved != 0x1234)
        return 7;
    *reg(DMA_COMMAND) = DMA_ACKNOWLEDGE;

    asm volatile("csrw mtvec, %0" :: "r"(handler) : "memory");
    asm volatile("csrci mstatus, 8\n\tcsrs mie, %0" :: "r"(UINT64_C(1) << 11) : "memory");
    start((uintptr_t)source, (uintptr_t)destination, 17);
    asm volatile("wfi\n\tcsrsi mstatus, 8" ::: "memory");
    while (!interrupts) {}
    asm volatile("csrci mstatus, 8" ::: "memory");
    if (bad_interrupt || interrupts != 1 || wait_for_copy() != DMA_DONE)
        return 8;
    for (unsigned index = 0; index < 17; ++index) {
        if (source[index] != destination[index])
            return 9;
    }
    return 0;
}
