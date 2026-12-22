/*
 * Advisory locks through the in-thread kernel on a file in the directory
 * argv[1] names (default /tmp), so one program covers a tmpfs, a rootfs and
 * a host-backed file: record, OFD and flock(2) locks that succeed or
 * conflict at once, a SEEK_END range, a blocking OFD lock that waits until
 * another description's lock is released, and one that a signal
 * interrupts. Then flock(2) on the directory itself and an OFD lock on a
 * memfd. Two descriptions of one file conflict for OFD and flock locks even
 * within one process, so a second thread can wait on the main thread's
 * lock. Prints "ok" when every check passes.
 *
 * After the interrupted wait the same thread makes a blocking pipe read: a
 * thread holds at most one blocked-retry binding, so a binding the
 * interrupted lock request failed to release would make that read fail
 * with EBUSY instead of waiting.
 *
 * WHY C: the test exercises the lock calls as C programs make them,
 * through musl's fcntl, flock and memfd_create and its syscall glue.
 */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <signal.h>
#include <stdio.h>
#include <string.h>
#include <sys/file.h>
#include <sys/mman.h>
#include <time.h>
#include <unistd.h>

static int a, b;
static int data_pipe[2];
static int report_pipe[2];

#define CHECK(cond, what)                                                   \
    do {                                                                    \
        if (!(cond)) {                                                      \
            fprintf(stderr, "FAIL %s: %s (errno %d)\n", what, #cond, errno); \
            return 1;                                                       \
        }                                                                   \
    } while (0)

static int ofd_lock(int fd, int cmd, short type, off_t start) {
    struct flock l;
    memset(&l, 0, sizeof l);
    l.l_type = type;
    l.l_whence = SEEK_SET;
    l.l_start = start;
    l.l_len = 1;
    return fcntl(fd, cmd, &l);
}

static long long now_ms(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return (long long)t.tv_sec * 1000 + t.tv_nsec / 1000000;
}

static void sleep_ms(long ms) {
    struct timespec t = { ms / 1000, (ms % 1000) * 1000000L };
    while (nanosleep(&t, &t) != 0 && errno == EINTR) {}
}

static void on_usr1(int sig) { (void)sig; }

/* Waits for byte 20, which the main thread holds for about 300 ms. */
static void *wait_for_release(void *arg) {
    (void)arg;
    long long t0 = now_ms();
    int rc = ofd_lock(b, F_OFD_SETLKW, F_WRLCK, 20);
    long long waited = now_ms() - t0;
    long long out[2] = { rc == 0 ? 0 : errno, waited };
    write(report_pipe[1], out, sizeof out);
    if (rc == 0) ofd_lock(b, F_OFD_SETLK, F_UNLCK, 20);
    return NULL;
}

/* Waits for byte 30 until SIGUSR1 interrupts it, then reads the pipe. */
static void *interrupted_then_read(void *arg) {
    (void)arg;
    int rc = ofd_lock(b, F_OFD_SETLKW, F_WRLCK, 30);
    long long out[2] = { rc == 0 ? 0 : errno, 0 };
    write(report_pipe[1], out, sizeof out);
    char c = 0;
    ssize_t n = read(data_pipe[0], &c, 1);
    out[0] = n == 1 ? 0 : errno;
    out[1] = c;
    write(report_pipe[1], out, sizeof out);
    return NULL;
}

static int ofd_lock_from_end(int fd, short type) {
    struct flock l;
    memset(&l, 0, sizeof l);
    l.l_type = type;
    l.l_whence = SEEK_END;
    l.l_start = -1;
    l.l_len = 1;
    return fcntl(fd, F_OFD_SETLK, &l);
}

int main(int argc, char **argv) {
    const char *dir = argc > 1 ? argv[1] : "/tmp";
    char path[256];
    snprintf(path, sizeof path, "%s/direct-locks", dir);
    a = open(path, O_RDWR | O_CREAT | O_TRUNC, 0600);
    b = open(path, O_RDWR);
    CHECK(a >= 0 && b >= 0, "open");
    CHECK(pipe(data_pipe) == 0 && pipe(report_pipe) == 0, "pipe");

    /* Record locks belong to the process: its own lock never conflicts. */
    CHECK(ofd_lock(a, F_SETLK, F_WRLCK, 0) == 0, "F_SETLK");
    struct flock probe;
    memset(&probe, 0, sizeof probe);
    probe.l_type = F_WRLCK;
    probe.l_whence = SEEK_SET;
    probe.l_len = 1;
    CHECK(fcntl(b, F_GETLK, &probe) == 0 && probe.l_type == F_UNLCK, "F_GETLK own lock");
    CHECK(ofd_lock(a, F_SETLK, F_UNLCK, 0) == 0, "F_SETLK unlock");

    /* OFD locks conflict between descriptions. */
    CHECK(ofd_lock(a, F_OFD_SETLK, F_WRLCK, 10) == 0, "F_OFD_SETLK");
    errno = 0;
    CHECK(ofd_lock(b, F_OFD_SETLK, F_WRLCK, 10) == -1 && errno == EAGAIN, "F_OFD_SETLK conflict");
    memset(&probe, 0, sizeof probe);
    probe.l_type = F_WRLCK;
    probe.l_whence = SEEK_SET;
    probe.l_start = 10;
    probe.l_len = 1;
    CHECK(fcntl(b, F_OFD_GETLK, &probe) == 0 && probe.l_type == F_WRLCK && probe.l_pid == -1,
          "F_OFD_GETLK conflict");
    CHECK(ofd_lock(a, F_OFD_SETLK, F_UNLCK, 10) == 0, "F_OFD_SETLK unlock");

    /* A SEEK_END range starts at the file's size: the last of 4 bytes. */
    CHECK(write(a, "abcd", 4) == 4, "write");
    CHECK(ofd_lock_from_end(a, F_WRLCK) == 0, "SEEK_END lock");
    errno = 0;
    CHECK(ofd_lock(b, F_OFD_SETLK, F_WRLCK, 3) == -1 && errno == EAGAIN, "SEEK_END lock conflict");
    CHECK(ofd_lock(b, F_OFD_SETLK, F_WRLCK, 2) == 0 && ofd_lock(b, F_OFD_SETLK, F_UNLCK, 2) == 0,
          "SEEK_END lock covers one byte");
    CHECK(ofd_lock_from_end(a, F_UNLCK) == 0, "SEEK_END unlock");

    /* flock locks conflict between descriptions too. */
    CHECK(flock(a, LOCK_EX | LOCK_NB) == 0, "flock");
    errno = 0;
    CHECK(flock(b, LOCK_EX | LOCK_NB) == -1 && errno == EWOULDBLOCK, "flock conflict");
    CHECK(flock(a, LOCK_UN) == 0, "flock unlock");
    CHECK(flock(b, LOCK_SH) == 0 && flock(b, LOCK_UN) == 0, "flock after unlock");

    /* A blocking lock waits until the holder releases it. */
    CHECK(ofd_lock(a, F_OFD_SETLK, F_WRLCK, 20) == 0, "hold byte 20");
    pthread_t t;
    CHECK(pthread_create(&t, NULL, wait_for_release, NULL) == 0, "pthread_create");
    sleep_ms(300);
    CHECK(ofd_lock(a, F_OFD_SETLK, F_UNLCK, 20) == 0, "release byte 20");
    long long report[2];
    CHECK(read(report_pipe[0], report, sizeof report) == sizeof report, "wait report");
    CHECK(report[0] == 0, "F_OFD_SETLKW after release");
    CHECK(report[1] >= 250, "F_OFD_SETLKW waited for the release");
    pthread_join(t, NULL);

    /* A signal interrupts a blocking lock request with EINTR. */
    struct sigaction sa;
    memset(&sa, 0, sizeof sa);
    sa.sa_handler = on_usr1; /* no SA_RESTART */
    CHECK(sigaction(SIGUSR1, &sa, NULL) == 0, "sigaction");
    CHECK(ofd_lock(a, F_OFD_SETLK, F_WRLCK, 30) == 0, "hold byte 30");
    CHECK(pthread_create(&t, NULL, interrupted_then_read, NULL) == 0, "pthread_create");
    sleep_ms(200);
    CHECK(pthread_kill(t, SIGUSR1) == 0, "pthread_kill");
    CHECK(read(report_pipe[0], report, sizeof report) == sizeof report, "interrupt report");
    CHECK(report[0] == EINTR, "F_OFD_SETLKW interrupted");
    /* The interrupted request released its binding: the read can wait. */
    sleep_ms(100);
    CHECK(write(data_pipe[1], "x", 1) == 1, "pipe write");
    CHECK(read(report_pipe[0], report, sizeof report) == sizeof report, "read report");
    CHECK(report[0] == 0 && report[1] == 'x', "blocking read after the interrupted lock");
    pthread_join(t, NULL);
    CHECK(ofd_lock(a, F_OFD_SETLK, F_UNLCK, 30) == 0, "release byte 30");
    CHECK(ofd_lock(b, F_OFD_SETLK, F_WRLCK, 30) == 0, "byte 30 free");

    close(a);
    close(b);
    unlink(path);

    /* flock(2) on the directory, through two descriptions. */
    int d1 = open(dir, O_RDONLY | O_DIRECTORY), d2 = open(dir, O_RDONLY | O_DIRECTORY);
    CHECK(d1 >= 0 && d2 >= 0, "open directory");
    CHECK(flock(d1, LOCK_EX | LOCK_NB) == 0, "directory flock");
    errno = 0;
    CHECK(flock(d2, LOCK_SH | LOCK_NB) == -1 && errno == EWOULDBLOCK, "directory flock conflict");
    CHECK(flock(d1, LOCK_UN) == 0 && flock(d2, LOCK_SH) == 0 && flock(d2, LOCK_UN) == 0,
          "directory flock after unlock");
    close(d1);
    close(d2);

    /* An OFD lock on a memfd, whose identity is its open description. */
    int m = memfd_create("direct-locks", 0);
    CHECK(m >= 0 && ftruncate(m, 8) == 0, "memfd");
    CHECK(ofd_lock(m, F_OFD_SETLKW, F_WRLCK, 0) == 0 && ofd_lock(m, F_OFD_SETLK, F_UNLCK, 0) == 0,
          "memfd lock");
    close(m);
    puts("ok");
    return 0;
}
