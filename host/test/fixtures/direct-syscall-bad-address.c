/*
 * System calls with addresses that no memory has. syscall() takes its
 * arguments as long, so on wasm32 -1 reaches the kernel as a 64-bit -1.
 * Each has to fail with EFAULT, wherever the kernel serves it.
 */
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <sys/syscall.h>
#include <unistd.h>

#define REFUSED(call) (errno = 0, (call) == -1 && errno == EFAULT)

int main(void)
{
    static const long addresses[] = { -1, -4096, 0x7fffffff };
    int fd = open("/tmp/bad-address", O_CREAT | O_RDWR | O_TRUNC, 0600);
    if (fd < 0) return 10;
    for (int i = 0; i < 3; i++) {
        long at = addresses[i];
        if (!REFUSED(syscall(SYS_open, at, O_RDONLY))) return 20 + i;
        if (!REFUSED(syscall(SYS_openat, AT_FDCWD, at, O_RDONLY))) return 30 + i;
        if (!REFUSED(syscall(SYS_access, at, F_OK))) return 40 + i;
        if (!REFUSED(syscall(SYS_chdir, at))) return 50 + i;
        if (!REFUSED(syscall(SYS_write, fd, at, 16))) return 60 + i;
    }
    printf("ok\n");
    return 0;
}
