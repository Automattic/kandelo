/*
 * Experimental kandelo.syscall.v1 subkernel entry, through the import itself.
 *
 * argv[1] "on": the host runs with experimentalSubkernel. Eligible calls run
 * on the process Worker; calls that would block, oversized transfers, other
 * syscalls and malformed packets are declined, so libc takes the channel path.
 * argv[1] "off": the host supplies the import without a subkernel, and every
 * call is declined.
 */
#define _GNU_SOURCE

#include <errno.h>
#include <fcntl.h>
#include <semaphore.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

#define SYS_PSYNC 602
#define PSYNC_SEM_TRYWAIT 4
#define PSYNC_SEM_POST 6

struct packet {
    int32_t number;
    int32_t pad;
    int64_t args[6];
    int64_t ret;
};

__attribute__((import_module("kandelo.syscall.v1"), import_name("__kandelo_syscall_v1")))
int __kandelo_syscall_v1(void *packet, unsigned capacity, unsigned flags);

static int failures;
static char oversized[70000];

static int call(long number, long a, long b, long c, unsigned capacity, unsigned flags, long *ret)
{
    struct packet packet = { (int32_t)number, 0, { a, b, c, 0, 0, 0 }, 0 };
    int accepted = __kandelo_syscall_v1(&packet, capacity, flags);
    *ret = (long)packet.ret;
    return accepted;
}

static void expect_done(long number, long a, long b, long c, long expected, const char *step)
{
    long ret;
    int accepted = call(number, a, b, c, sizeof(struct packet), 0, &ret);
    if (accepted == 1 && ret == expected)
        return;
    fprintf(stderr, "%s: accepted=%d ret=%ld, expected accepted=1 ret=%ld\n", step, accepted, ret, expected);
    failures++;
}

static void expect_declined(long number, long a, long b, long c, unsigned capacity, unsigned flags,
    const char *step)
{
    long ret;
    int accepted = call(number, a, b, c, capacity, flags, &ret);
    if (accepted == 0 && ret == 0)
        return;
    fprintf(stderr, "%s: accepted=%d ret=%ld, expected a declined call\n", step, accepted, ret);
    failures++;
}

static void fill(int fd)
{
    char block[4096] = {0};
    int flags = fcntl(fd, F_GETFL);
    fcntl(fd, F_SETFL, flags | O_NONBLOCK);
    while (write(fd, block, sizeof block) > 0 || errno == EINTR)
        ;
    fcntl(fd, F_SETFL, flags);
}

static void run_on(void)
{
    char buffer[16] = {0};
    int devnull = open("/dev/null", O_WRONLY);
    int data[2], empty[2], nonblocking[2], full[2];
    sem_t *semaphore = mmap(NULL, 4096, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
    if (devnull < 0 || pipe(data) || pipe(empty) || pipe2(nonblocking, O_NONBLOCK) || pipe(full)
        || semaphore == MAP_FAILED || sem_init(semaphore, 1, 0)) {
        fprintf(stderr, "setup: %s\n", strerror(errno));
        failures++;
        return;
    }
    fill(full[1]);
    unsigned size = sizeof(struct packet);

    expect_done(SYS_getpid, 0, 0, 0, getpid(), "getpid");
    expect_done(SYS_write, devnull, (long)buffer, sizeof buffer, sizeof buffer, "write /dev/null");
    expect_done(SYS_write, 999, (long)buffer, sizeof buffer, -EBADF, "write to a closed fd");

    expect_done(SYS_write, data[1], (long)"foo", 3, 3, "pipe write");
    expect_done(SYS_read, data[0], (long)buffer, sizeof buffer, 3, "pipe read");
    if (memcmp(buffer, "foo", 3) != 0) {
        fprintf(stderr, "pipe read: got %.3s, expected foo\n", buffer);
        failures++;
    }

    expect_declined(SYS_read, empty[0], (long)buffer, sizeof buffer, size, 0, "read from an empty pipe");
    expect_declined(SYS_read, nonblocking[0], (long)buffer, sizeof buffer, size, 0,
        "non-blocking read from an empty pipe");
    expect_declined(SYS_write, full[1], (long)buffer, sizeof buffer, size, 0, "write to a full pipe");
    expect_declined(SYS_write, devnull, (long)oversized, sizeof oversized, size, 0, "oversized write");
    expect_declined(SYS_getppid, 0, 0, 0, size, 0, "getppid");
    expect_declined(SYS_getpid, 0, 0, 0, size - 1, 0, "short packet capacity");
    expect_declined(SYS_getpid, 0, 0, 0, size, 1, "non-zero flags");

    expect_done(SYS_PSYNC, PSYNC_SEM_TRYWAIT, (long)semaphore, 0, -EAGAIN, "sem try-wait at zero");
    expect_done(SYS_PSYNC, PSYNC_SEM_POST, (long)semaphore, 0, 0, "sem post");
    expect_done(SYS_PSYNC, PSYNC_SEM_TRYWAIT, (long)semaphore, 0, 0, "sem try-wait at one");

    pid_t child = fork();
    if (child == 0) {
        expect_done(SYS_getpid, 0, 0, 0, getpid(), "getpid in a forked child");
        _exit(failures ? 1 : 0);
    }
    int status = 0;
    if (child < 0 || waitpid(child, &status, 0) != child || !WIFEXITED(status) || WEXITSTATUS(status) != 0) {
        fprintf(stderr, "forked child failed\n");
        failures++;
    }
}

static void run_off(void)
{
    char buffer[16] = {0};
    int devnull = open("/dev/null", O_WRONLY);
    unsigned size = sizeof(struct packet);
    expect_declined(SYS_getpid, 0, 0, 0, size, 0, "getpid without a subkernel");
    expect_declined(SYS_write, devnull, (long)buffer, sizeof buffer, size, 0, "write without a subkernel");
}

int main(int argc, char **argv)
{
    if (argc != 2 || (strcmp(argv[1], "on") && strcmp(argv[1], "off"))) {
        fprintf(stderr, "usage: subkernel_syscall_test on|off\n");
        return 2;
    }
    if (strcmp(argv[1], "on") == 0)
        run_on();
    else
        run_off();
    if (failures)
        return 1;
    puts("SUBKERNEL_PASS");
    return 0;
}
