/*
 * Probe for libc's direct syscall glue (docs/in-thread-kernel.md): repeats
 * each syscall the in-thread kernel may run, on kernel-owned objects (a pipe,
 * a /tmp file), and exits non-zero at the first wrong result. Used by
 * host/test/direct-syscall-glue.test.ts and
 * apps/browser-demos/test/direct-syscall-glue.spec.ts.
 */
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>

int main(void)
{
    pid_t pid = getpid();
    for (int i = 0; i < 100; i++)
        if (getpid() != pid) return 10;
    if (getppid() < 0) return 11;
    struct timespec ts;
    if (clock_gettime(CLOCK_MONOTONIC, &ts) != 0) return 12;

    int p[2];
    char buf[8];
    if (pipe(p) != 0) return 13;
    for (int i = 0; i < 50; i++) {
        if (write(p[1], "ping", 4) != 4) return 14;
        if (read(p[0], buf, 4) != 4 || memcmp(buf, "ping", 4) != 0) return 15;
    }
    close(p[0]);
    close(p[1]);

    int fd = open("/tmp/direct-probe", O_CREAT | O_RDWR | O_TRUNC, 0600);
    if (fd < 0) return 16;
    if (write(fd, "hello", 5) != 5) return 17;
    if (lseek(fd, 0, SEEK_SET) != 0) return 18;
    if (read(fd, buf, 5) != 5 || memcmp(buf, "hello", 5) != 0) return 19;
    struct stat st;
    if (fstat(fd, &st) != 0 || st.st_size != 5) return 20;
    if (close(fd) != 0) return 21;

    printf("ok\n");
    return 0;
}
