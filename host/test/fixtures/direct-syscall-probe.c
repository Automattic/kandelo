/*
 * Probe for the in-thread kernel path (docs/in-thread-kernel.md): repeats
 * each syscall the in-thread kernel may run, on kernel-owned objects (a pipe,
 * a /tmp file), and exits non-zero at the first wrong result. Used by
 * host/node/test/direct-syscall-glue.test.ts and
 * apps/browser-demos/test/direct-syscall-glue.spec.ts.
 */
#include <fcntl.h>
#include <signal.h>
#include <stdio.h>
#include <string.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>

static volatile sig_atomic_t caught;

static void on_usr1(int sig)
{
    (void)sig;
    caught++;
}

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

    /* Block and restore as bash does around its job table: with no signal
     * pending, each call runs in the process Worker. */
    sigset_t chld, before, old, now;
    sigemptyset(&chld);
    sigaddset(&chld, SIGCHLD);
    if (sigprocmask(SIG_SETMASK, NULL, &before) != 0) return 22;
    for (int i = 0; i < 50; i++) {
        if (sigprocmask(SIG_BLOCK, &chld, &old) != 0) return 23;
        if (sigismember(&old, SIGCHLD)) return 24;
        if (sigprocmask(SIG_SETMASK, &old, NULL) != 0) return 25;
    }
    if (sigprocmask(SIG_SETMASK, NULL, &now) != 0 || sigismember(&now, SIGCHLD)) return 26;

    /* A blocked signal that is pending is delivered by the unblocking call,
     * before it returns. */
    sigset_t usr1;
    sigemptyset(&usr1);
    sigaddset(&usr1, SIGUSR1);
    if (signal(SIGUSR1, on_usr1) == SIG_ERR) return 27;
    if (sigprocmask(SIG_BLOCK, &usr1, NULL) != 0) return 28;
    if (raise(SIGUSR1) != 0 || caught != 0) return 29;
    if (sigprocmask(SIG_UNBLOCK, &usr1, NULL) != 0) return 30;
    if (caught != 1) return 31;

    printf("ok\n");
    return 0;
}
