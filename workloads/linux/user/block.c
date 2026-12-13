#define _GNU_SOURCE
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>

int main(void) {
    static _Alignas(4096) unsigned char data[4096];
    static _Alignas(4096) unsigned char copy[4096];
    int fd = open("/block-proof", O_CREAT | O_EXCL | O_RDWR | O_DIRECT, 0600);
    for (size_t i = 0; i < sizeof(data); ++i)
        data[i] = (unsigned char)(i ^ (i >> 8));
    if (fd < 0 || write(fd, data, sizeof(data)) != sizeof(data) || fsync(fd)) {
        puts("VIRTIO-BLK: ROOT WRITE FAIL");
        return 1;
    }
    puts("VIRTIO-BLK: ROOT SYNCED");
    fflush(stdout);
    if (usleep(200000) || pread(fd, copy, sizeof(copy), 0) != sizeof(copy) || close(fd) ||
        memcmp(data, copy, sizeof(data))) {
        puts("VIRTIO-BLK: ROOT WRITE FAIL");
        return 1;
    }
    puts("VIRTIO-BLK: ROOT WRITE PASS");
    return 0;
}
