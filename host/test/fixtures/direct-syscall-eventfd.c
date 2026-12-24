/*
 * eventfd reads and writes through the in-thread kernel
 * (docs/in-thread-kernel.md). argv[1] is "direct" (default) or "mixed", in
 * which the child of each exchange attaches a System V segment and so makes
 * every later call on the channel while its parent stays in its
 * Worker, as in direct-syscall-stream.c. The exchanges are lockstep, so a lost
 * wakeup hangs the program instead of slowing it.
 *
 * Prints "ok" when every check passes.
 *
 * WHY C: the test exercises eventfd as C programs use it, through musl and
 * its syscall glue.
 */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/eventfd.h>
#include <sys/ipc.h>
#include <sys/shm.h>
#include <sys/uio.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define CHECK(cond)                                                         \
    do {                                                                    \
        if (!(cond)) {                                                      \
            fprintf(stderr, "FAIL line %d: %s (errno %d)\n", __LINE__, #cond, errno); \
            _exit(1);                                                       \
        }                                                                   \
    } while (0)

enum { ROUNDS = 1000, WRITERS = 4, WRITES = 250 };
#define FULL (UINT64_MAX - 1)

static int mixed;

static void sleep_ms(long ms)
{
    struct timespec t = { ms / 1000, (ms % 1000) * 1000000L };
    while (nanosleep(&t, &t) != 0 && errno == EINTR) {}
}

static pid_t start_peer(void)
{
    pid_t pid = fork();
    CHECK(pid >= 0);
    if (pid == 0 && mixed) {
        int segment = shmget(IPC_PRIVATE, 4096, IPC_CREAT | 0600);
        CHECK(segment >= 0 && shmat(segment, NULL, 0) != (void *)-1);
        CHECK(shmctl(segment, IPC_RMID, NULL) == 0);
    }
    return pid;
}

static void reap(pid_t pid)
{
    int status;
    CHECK(waitpid(pid, &status, 0) == pid);
    CHECK(WIFEXITED(status) && WEXITSTATUS(status) == 0);
}

static void add(int fd, uint64_t value) { CHECK(write(fd, &value, sizeof value) == sizeof value); }

static uint64_t take(int fd)
{
    uint64_t value = 0;
    CHECK(read(fd, &value, sizeof value) == sizeof value);
    return value;
}

/* Each side waits for the other's value before it answers. */
static void lockstep(void)
{
    int ping = eventfd(0, 0), pong = eventfd(0, EFD_SEMAPHORE);
    CHECK(ping >= 0 && pong >= 0);
    pid_t pid = start_peer();
    for (uint64_t i = 1; i <= ROUNDS; i++) {
        if (pid == 0) {
            CHECK(take(ping) == i);
            add(pong, 1);
        } else {
            add(ping, i);
            CHECK(take(pong) == 1);
        }
    }
    if (pid == 0) _exit(0);
    reap(pid);
    CHECK(close(ping) == 0 && close(pong) == 0);
}

/* The writer waits for room: every write needs the reader's last read. */
static void full_counter(int child_writes)
{
    int fd = eventfd(0, 0);
    CHECK(fd >= 0);
    pid_t pid = start_peer();
    if ((pid == 0) == child_writes) {
        for (int i = 0; i < ROUNDS; i++) add(fd, FULL);
    } else {
        for (int i = 0; i < ROUNDS; i++) CHECK(take(fd) == FULL);
    }
    if (pid == 0) _exit(0);
    reap(pid);
    CHECK(close(fd) == 0);
}

static int shared_fd;
static void *write_ones(void *arg)
{
    for (int i = 0; i < WRITES; i++) add(shared_fd, 1);
    return arg;
}

/* Several threads write and two threads read a semaphore: no count is lost. */
static void *take_ones(void *arg)
{
    for (int i = 0; i < WRITERS * WRITES / 2; i++) CHECK(take(shared_fd) == 1);
    return arg;
}

static void threads(void)
{
    pthread_t writers[WRITERS], readers[2];
    uint64_t left;
    shared_fd = eventfd(0, EFD_SEMAPHORE);
    CHECK(shared_fd >= 0);
    for (int i = 0; i < 2; i++) CHECK(pthread_create(&readers[i], NULL, take_ones, NULL) == 0);
    for (int i = 0; i < WRITERS; i++) CHECK(pthread_create(&writers[i], NULL, write_ones, NULL) == 0);
    for (int i = 0; i < WRITERS; i++) CHECK(pthread_join(writers[i], NULL) == 0);
    for (int i = 0; i < 2; i++) CHECK(pthread_join(readers[i], NULL) == 0);
    CHECK(fcntl(shared_fd, F_SETFL, O_NONBLOCK) == 0);
    CHECK(read(shared_fd, &left, sizeof left) == -1 && errno == EAGAIN);
    CHECK(close(shared_fd) == 0);
}

static void values(void)
{
    uint64_t value = 7;
    int fd = eventfd(3, EFD_NONBLOCK);
    CHECK(fd >= 0);
    CHECK(read(fd, &value, 4) == -1 && errno == EINVAL);
    CHECK(take(fd) == 3);
    CHECK(read(fd, &value, sizeof value) == -1 && errno == EAGAIN);
    value = UINT64_MAX;
    CHECK(write(fd, &value, sizeof value) == -1 && errno == EINVAL);
    add(fd, FULL);
    value = 1;
    CHECK(write(fd, &value, sizeof value) == -1 && errno == EAGAIN);
    uint32_t halves[2];
    struct iovec iov[2] = { { &halves[0], 4 }, { &halves[1], 4 } };
    CHECK(readv(fd, iov, 2) == 8 && halves[0] == 0xfffffffeu && halves[1] == 0xffffffffu);
    CHECK(close(fd) == 0);
    CHECK(read(fd, &value, sizeof value) == -1 && errno == EBADF);
}

/* ---- One thread asleep in a read, and what ends it. ---- */

struct sleeper {
    pthread_t thread;
    int fd, ready[2];
    ssize_t n;
    int error;
    uint64_t value;
};

static void *sleep_in_read(void *arg)
{
    struct sleeper *s = arg;
    CHECK(write(s->ready[1], "r", 1) == 1);
    s->n = read(s->fd, &s->value, sizeof s->value);
    s->error = errno;
    return NULL;
}

static void begin_sleep(struct sleeper *s, int fd)
{
    char c;
    memset(s, 0, sizeof *s);
    s->fd = fd;
    CHECK(pipe(s->ready) == 0);
    CHECK(pthread_create(&s->thread, NULL, sleep_in_read, s) == 0);
    CHECK(read(s->ready[0], &c, 1) == 1);
    sleep_ms(30); /* let it enter the read; either order must work */
}

static void end_sleep(struct sleeper *s, void **result)
{
    CHECK(pthread_join(s->thread, result) == 0);
    CHECK(close(s->ready[0]) == 0 && close(s->ready[1]) == 0);
}

static volatile sig_atomic_t handled;
static void on_signal(int sig) { (void)sig; handled++; }

static void ends(void)
{
    struct sleeper s;
    void *result;
    int fd = eventfd(0, 0);
    CHECK(fd >= 0);

    struct sigaction action = { .sa_handler = on_signal };
    CHECK(sigaction(SIGUSR1, &action, NULL) == 0);
    begin_sleep(&s, fd);
    CHECK(pthread_kill(s.thread, SIGUSR1) == 0);
    end_sleep(&s, NULL);
    CHECK(s.n == -1 && s.error == EINTR && handled == 1);

    action.sa_flags = SA_RESTART;
    CHECK(sigaction(SIGUSR1, &action, NULL) == 0);
    begin_sleep(&s, fd);
    CHECK(pthread_kill(s.thread, SIGUSR1) == 0);
    while (handled != 2) sleep_ms(1);
    add(fd, 5);
    end_sleep(&s, NULL);
    CHECK(s.n == sizeof s.value && s.value == 5 && handled == 2);

    begin_sleep(&s, fd);
    CHECK(pthread_cancel(s.thread) == 0);
    end_sleep(&s, &result);
    CHECK(result == PTHREAD_CANCELED);

    /* Another thread reuses the number for a readable eventfd: the waiting
     * read keeps the one it named, reached here through a duplicate. */
    int same = dup(fd), other = eventfd(9, 0);
    CHECK(same >= 0 && other >= 0);
    begin_sleep(&s, fd);
    CHECK(dup2(other, fd) == fd);
    add(same, 4);
    end_sleep(&s, NULL);
    CHECK(s.n == sizeof s.value && s.value == 4);
    CHECK(take(fd) == 9);
    CHECK(close(fd) == 0 && close(same) == 0 && close(other) == 0);
}

int main(int argc, char **argv)
{
    mixed = argc > 1 && strcmp(argv[1], "mixed") == 0;
    lockstep();
    full_counter(0);
    full_counter(1);
    threads();
    values();
    ends();
    printf("ok\n");
    return 0;
}
