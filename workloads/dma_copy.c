#include <stdint.h>

static volatile uint64_t interrupts;
static volatile uint64_t bad_interrupt;

static uint8_t source_byte(unsigned index)
{
    return (uint8_t)(3 * index + 1);
}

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

static void enable_interrupt_wait(void)
{
    asm volatile("csrw mtvec, %0" :: "r"(handler) : "memory");
    asm volatile("csrci mstatus, 8\n\tcsrs mie, %0" :: "r"(UINT64_C(1) << 11) : "memory");
}

static int finish_interrupt_wait(void)
{
    asm volatile("wfi\n\tcsrsi mstatus, 8" ::: "memory");
    while (!interrupts) {}
    asm volatile("csrci mstatus, 8" ::: "memory");
    return !bad_interrupt && interrupts == 1 && wait_for_copy() == DMA_DONE;
}

static int sample(uint64_t mode, volatile uint8_t *source, volatile uint8_t *destination)
{
    volatile uint64_t *scratch = (volatile uint64_t *)(uintptr_t)SCRATCH_BASE;
    if (mode != MODE_CPU) {
        enable_interrupt_wait();
        start((uintptr_t)source, (uintptr_t)destination, COPY_BYTES);
    }
    if (mode == MODE_CPU || mode == MODE_BOTH) {
        for (unsigned index = 0; index < CPU_ITERATIONS; ++index)
            *scratch = *scratch + 1;
        if (*scratch != CPU_ITERATIONS)
            return 20;
    }
    if (mode != MODE_CPU && !finish_interrupt_wait())
        return 21;
    if (mode == MODE_CORRUPT)
        destination[0] ^= 1;
    for (unsigned index = 0; index < COPY_BYTES; ++index) {
        if (source[index] != source_byte(index) ||
            destination[index] != (mode == MODE_CPU ? 0 : source[index]))
            return 22;
    }
    if (destination[-1] != 0xfe || destination[COPY_BYTES] != 0xfd)
        return 23;
    return 0;
}

static int check_reservations(void)
{
    volatile uint64_t *reserved = (volatile uint64_t *)(uintptr_t)RESERVED;
    volatile uint64_t *replacement = (volatile uint64_t *)(uintptr_t)(RESERVED + 0x80);
    volatile uint8_t *neighbor = (volatile uint8_t *)(reserved + 1);
    const uint64_t initial = 0x6543;
    const uint64_t copied = 0x1234;
    const uint64_t stored = 0x9999;
    const unsigned width = sizeof(*reserved);
    static const struct {
        unsigned offset, size;
    } writes[] = RESERVATION_WRITES;
    *replacement = copied;
    for (unsigned i = 0; i < sizeof(writes) / sizeof(writes[0]); ++i) {
        unsigned offset = writes[i].offset;
        unsigned size = writes[i].size;
        uint64_t expected[2] = {offset < width ? initial : stored, 0xfe};
        for (unsigned j = 0; j < size; ++j)
            ((uint8_t *)expected)[offset + j] = ((const uint8_t *)&copied)[j];
        *reserved = initial;
        *neighbor = 0xfe;
        sync();
        uint64_t old, rejected;
        asm volatile("lr.d %0, (%1)" : "=&r"(old) : "r"(reserved) : "memory");
        start((uintptr_t)replacement, (uintptr_t)reserved + offset, size);
        if (wait_for_copy() != DMA_DONE)
            return 6;
        asm volatile("sc.d %0, %2, (%1)" : "=&r"(rejected) : "r"(reserved), "r"(stored) : "memory");
        if (old != initial || rejected != (offset < width) || *reserved != expected[0] ||
            *neighbor != (uint8_t)expected[1])
            return 7;
        *reg(DMA_COMMAND) = DMA_ACKNOWLEDGE;
    }
    return 0;
}

static int reset_copy(void)
{
    volatile uint8_t *source = (volatile uint8_t *)(uintptr_t)RESET_SOURCE;
    volatile uint8_t *destination = (volatile uint8_t *)(uintptr_t)RESET_DESTINATION;
    for (unsigned index = 0; index < RESET_BYTES; ++index) {
        source[index] = 0x27;
        destination[index] = 0x58;
    }
    start((uintptr_t)source, (uintptr_t)destination, RESET_BYTES);
    if (*reg(DMA_STATUS) != DMA_BUSY)
        return 10;
    *reg(DMA_COMMAND) = DMA_RESET;
    if (wait_for_copy() != DMA_RESET_DONE)
        return 11;

    unsigned checked = 0;
    uint64_t ranges = *reg(DMA_RANGE_COUNT);
    for (uint64_t range = 0; range < ranges; ++range) {
        *reg(DMA_RANGE_INDEX) = range;
        uint64_t offset = *reg(DMA_RANGE_OFFSET);
        uint64_t width = *reg(DMA_RANGE_LENGTH);
        if (offset < checked || offset >= RESET_BYTES || width == 0 ||
            width > RESET_BYTES - offset)
            return 12;
        while (checked < offset)
            if (destination[checked++] != 0x58)
                return 13;
        while (checked < offset + width)
            if (destination[checked++] != 0x27)
                return 14;
    }
    while (checked < RESET_BYTES)
        if (destination[checked++] != 0x58)
            return 15;
    *reg(DMA_COMMAND) = DMA_ACKNOWLEDGE;
    return 0;
}

int workload_main(void)
{
    volatile uint8_t *source = (volatile uint8_t *)(uintptr_t)COPY_SOURCE;
    volatile uint8_t *destination = (volatile uint8_t *)(uintptr_t)COPY_DESTINATION;
    volatile uint64_t *scratch = (volatile uint64_t *)(uintptr_t)SCRATCH_BASE;
    const unsigned length = COPY_BYTES;

    for (unsigned index = 0; index < length; ++index) {
        source[index] = source_byte(index);
        destination[index] = 0;
    }
    destination[-1] = 0xfe;
    destination[length] = 0xfd;
    uint64_t mode = *(volatile uint64_t *)(uintptr_t)MODE_ADDRESS;
    if (mode != 0 && mode != MODE_MISDIRECT)
        return sample(mode, source, destination);
    start((uintptr_t)source, (uintptr_t)destination, length);
    for (unsigned index = 0; index < CPU_ITERATIONS; ++index)
        *scratch = *scratch + 1;
    if (wait_for_copy() != DMA_DONE || *scratch != CPU_ITERATIONS)
        return 1;
    if (*reg(DMA_RANGE_COUNT) != 1 || *reg(DMA_RANGE_OFFSET) != 0 ||
        *reg(DMA_RANGE_LENGTH) != length)
        return 2;
    for (unsigned index = 0; index < length; ++index) {
        if (source[index] != source_byte(index) || source[index] != destination[index])
            return 3;
    }
    if (destination[-1] != 0xfe || destination[length] != 0xfd)
        return 4;
    *reg(DMA_COMMAND) = DMA_ACKNOWLEDGE;

    start((uintptr_t)source, (uintptr_t)source + 1, 8);
    if (wait_for_copy() != DMA_FAILED || *reg(DMA_RANGE_COUNT) != 0 || source[1] != 4)
        return 5;
    *reg(DMA_COMMAND) = DMA_ACKNOWLEDGE;

    int reservation = check_reservations();
    if (reservation)
        return reservation;

    int reset = reset_copy();
    if (reset)
        return reset;
    for (unsigned index = 0; index < INTERRUPT_BYTES; ++index)
        destination[index] = (uint8_t)~source_byte(index);
    destination[INTERRUPT_BYTES] = 0xfd;
    enable_interrupt_wait();
    uintptr_t target = mode == MODE_MISDIRECT ? RESET_DESTINATION : (uintptr_t)destination;
    start((uintptr_t)source, target, INTERRUPT_BYTES);
    if (!finish_interrupt_wait())
        return 8;
    for (unsigned index = 0; index < INTERRUPT_BYTES; ++index) {
        if (source[index] != source_byte(index) || source[index] != destination[index])
            return 9;
    }
    if (destination[-1] != 0xfe || destination[INTERRUPT_BYTES] != 0xfd)
        return 16;
    return 0;
}
