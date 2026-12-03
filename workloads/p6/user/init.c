#define _GNU_SOURCE
#include <errno.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/mman.h>
#include <sys/reboot.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static int selftest(void)
{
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
        execl("/bin/busybox", "busybox", "sh", "-c", "echo 'P6-INIT: BUSYBOX'", (char *)NULL);
        _exit(5);
    }

    int status;
    if (waitpid(child, &status, 0) != child || !WIFEXITED(status) || WEXITSTATUS(status))
        return 6;
    for (size_t i = 0; i < length; ++i)
        if (memory[i] != (uint8_t)(i * 17 + 3))
            return 7;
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
    puts("P6-INIT: START");
    int status = selftest();
    if (status)
        printf("P6-INIT: FAIL %d\n", status);
    else
        puts("P6-INIT: PASS");
    if (reboot(RB_POWER_OFF) < 0)
        perror("poweroff");
    return EXIT_FAILURE;
}
