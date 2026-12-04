#define _GNU_SOURCE
#include <errno.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static int selftest(void)
{
    char init[64];
    ssize_t size = readlink("/proc/1/exe", init, sizeof(init) - 1);
    if (getpid() == 1 || size < 0)
        return 10;
    init[size] = '\0';
    if (strcmp(init, "/bin/busybox"))
        return 11;
    puts("LINUX-SELFTEST: INIT BUSYBOX");

    long page = sysconf(_SC_PAGESIZE);
    if (page <= 0)
        return 1;
    size_t length = (size_t)page * 3;
    volatile uint8_t *memory = mmap(NULL, length, PROT_READ | PROT_WRITE,
                                    MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (memory == MAP_FAILED)
        return 2;
    for (size_t i = 0; i < length; ++i)
        memory[i] = (uint8_t)(i * 17 + 3);

    pid_t child = fork();
    if (child < 0)
        return 3;
    if (child == 0) {
        for (size_t i = 0; i < length; ++i) {
            if (memory[i] != (uint8_t)(i * 17 + 3))
                _exit(4);
            memory[i] = 0;
        }
        execl("/bin/busybox", "busybox", "sh", "-c", "echo 'LINUX-SELFTEST: BUSYBOX'", (char *)NULL);
        _exit(5);
    }

    int status;
    if (waitpid(child, &status, 0) != child || !WIFEXITED(status) || WEXITSTATUS(status))
        return 6;
    for (size_t i = 0; i < length; ++i)
        if (memory[i] != (uint8_t)(i * 17 + 3))
            return 7;
    uint64_t checksum = 0;
    for (size_t pass = 0; pass < 128; ++pass)
        for (size_t i = 0; i < length; ++i)
            checksum += memory[i];
    if (checksum != (uint64_t)128 * (length / 256) * 32640)
        return 12;
    if (munmap((void *)memory, length))
        return 8;
    struct timespec delay = {.tv_nsec = 10000000};
    while (nanosleep(&delay, &delay))
        if (errno != EINTR)
            return 9;
    return 0;
}

int main(void)
{
    setbuf(stdout, NULL);
    puts("LINUX-SELFTEST: START");
    int status = selftest();
    if (status)
        printf("LINUX-SELFTEST: FAIL %d\n", status);
    else
        puts("LINUX-SELFTEST: PASS");
    return status ? EXIT_FAILURE : EXIT_SUCCESS;
}
