/* subkernel-latency.c — Compare the channel path with the experimental
 * kandelo.syscall.v1 subkernel entry.
 *
 * argv[1] is "libc" (ordinary libc calls) or "direct" (try the subkernel
 * import first, then libc when it declines). Prints one <case>_ns metric per
 * line, then direct_calls and channel_calls for the direct attempts. */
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
#include <time.h>
#include <unistd.h>

#define ITERATIONS 5000
#define ROUNDS 2000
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

static int direct;
static long direct_calls;
static long channel_calls;

static long sys(long number, long a, long b, long c) {
    if (direct) {
        struct packet packet = { (int32_t)number, 0, { a, b, c, 0, 0, 0 }, 0 };
        if (__kandelo_syscall_v1(&packet, sizeof packet, 0) == 1) {
            direct_calls++;
            return (long)packet.ret;
        }
        channel_calls++;
    }
    long result = syscall(number, a, b, c, 0, 0, 0);
    return result < 0 ? -errno : result;
}

static int give(sem_t *semaphore) {
    if (!direct) return sem_post(semaphore);
    return (int)sys(SYS_PSYNC, PSYNC_SEM_POST, (long)semaphore, 0);
}

static int take(sem_t *semaphore) {
    if (direct && sys(SYS_PSYNC, PSYNC_SEM_TRYWAIT, (long)semaphore, 0) == 0) return 0;
    return sem_wait(semaphore);
}

static double now_ns(void) {
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return (double)ts.tv_sec * 1e9 + ts.tv_nsec;
}

static int report(const char *name, double start, long count, long failures) {
    if (failures) {
        fprintf(stderr, "%s: %ld failed calls\n", name, failures);
        return 1;
    }
    printf("%s_ns=%.0f\n", name, (now_ns() - start) / count);
    return 0;
}

int main(int argc, char **argv) {
    if (argc != 2 || (strcmp(argv[1], "libc") && strcmp(argv[1], "direct"))) {
        fprintf(stderr, "usage: subkernel-latency libc|direct\n");
        return 2;
    }
    direct = strcmp(argv[1], "direct") == 0;

    char buffer[16] = {0};
    int devnull = open("/dev/null", O_WRONLY);
    int pipefd[2];
    sem_t *semaphores = mmap(NULL, 4096, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
    if (devnull < 0 || pipe(pipefd) || semaphores == MAP_FAILED
        || sem_init(&semaphores[0], 1, 0) || sem_init(&semaphores[1], 1, 0) || sem_init(&semaphores[2], 1, 0)) {
        fprintf(stderr, "setup failed: %s\n", strerror(errno));
        return 1;
    }
    long *child_calls = (long *)&semaphores[3];
    long pid = getpid();
    int failed = 0;

    for (int i = 0; i < 200; i++) sys(SYS_getpid, 0, 0, 0);
    direct_calls = 0;
    channel_calls = 0;

    long failures = 0;
    double start = now_ns();
    for (int i = 0; i < ITERATIONS; i++) failures += sys(SYS_getpid, 0, 0, 0) != pid;
    failed |= report("getpid", start, ITERATIONS, failures);

    failures = 0;
    start = now_ns();
    for (int i = 0; i < ITERATIONS; i++) failures += sys(SYS_write, devnull, (long)buffer, sizeof buffer) != sizeof buffer;
    failed |= report("write_devnull", start, ITERATIONS, failures);

    failures = 0;
    start = now_ns();
    for (int i = 0; i < ITERATIONS; i++) {
        failures += sys(SYS_write, pipefd[1], (long)buffer, sizeof buffer) != sizeof buffer;
        failures += sys(SYS_read, pipefd[0], (long)buffer, sizeof buffer) != sizeof buffer;
    }
    failed |= report("pipe_write_read_pair", start, ITERATIONS, failures);

    failures = 0;
    start = now_ns();
    for (int i = 0; i < ITERATIONS; i++) {
        failures += give(&semaphores[2]) != 0;
        failures += take(&semaphores[2]) != 0;
    }
    failed |= report("sem_post_wait_pair", start, ITERATIONS, failures);

    pid_t child = fork();
    if (child < 0) {
        fprintf(stderr, "fork failed: %s\n", strerror(errno));
        return 1;
    }
    if (child == 0) {
        direct_calls = 0;
        channel_calls = 0;
        for (int i = 0; i < ROUNDS; i++) {
            if (take(&semaphores[0]) || give(&semaphores[1])) _exit(1);
        }
        child_calls[0] = direct_calls;
        child_calls[1] = channel_calls;
        _exit(0);
    }
    failures = 0;
    start = now_ns();
    for (int i = 0; i < ROUNDS; i++) {
        failures += give(&semaphores[0]) != 0;
        failures += take(&semaphores[1]) != 0;
    }
    failed |= report("sem_pingpong_roundtrip", start, ROUNDS, failures);
    int status = 0;
    if (waitpid(child, &status, 0) != child || !WIFEXITED(status) || WEXITSTATUS(status) != 0) {
        fprintf(stderr, "ping-pong child failed\n");
        failed = 1;
    }

    printf("direct_calls=%ld\nchannel_calls=%ld\n", direct_calls + child_calls[0], channel_calls + child_calls[1]);
    return failed;
}
