#define _POSIX_C_SOURCE 200809L

#include <fcntl.h>
#include <stdio.h>
#include <stdint.h>
#include <sys/mman.h>
#include <time.h>
#include <unistd.h>

#ifndef ROUND_TRIP_ITERATIONS
#define ROUND_TRIP_ITERATIONS 10000
#endif

#ifndef ROUND_TRIP_PHASE_COUNT
#define ROUND_TRIP_PHASE_COUNT 5000
#endif

enum { warmup = 1000, iterations = ROUND_TRIP_ITERATIONS, rounds = 5 };

static double elapsed_us(struct timespec start, struct timespec end)
{
    return (end.tv_sec - start.tv_sec) * 1e6
        + (end.tv_nsec - start.tv_nsec) * 1e-3;
}

static int run_batch(pid_t pid, int fd, int reads)
{
    for (int i = 0; i < (reads < 0 ? warmup : iterations); ++i) {
        if (reads > 0) {
            char byte;
            if (pread(fd, &byte, 1, 0) != 1 || byte != 'k') return -1;
        } else if (getpid() != pid) {
            return -1;
        }
    }
    return 0;
}

#ifdef ROUND_TRIP_PHASES
extern int phase_enabled;
extern int phase_index;
extern int64_t phase_samples[ROUND_TRIP_PHASE_COUNT][5];
#endif

int main(void)
{
    const pid_t pid = getpid();
#ifdef ROUND_TRIP_PHASES
    if (pid <= 0 || run_batch(pid, -1, -1)) return 1;
    phase_enabled = 1;
    for (int i = 0; i < ROUND_TRIP_PHASE_COUNT; i++) {
        if (getpid() != pid) return 2;
    }
    phase_enabled = 0;
    if (phase_index != ROUND_TRIP_PHASE_COUNT) return 3;
    const int64_t origin = phase_samples[0][0];
    double totals[5] = {0};
    for (int i = 0; i < phase_index; i++) {
        for (int phase = 0; phase < 5; phase++) {
            totals[phase] += phase_samples[i][phase] - origin;
        }
    }
    printf("phases %lld", (long long)origin);
    for (int phase = 0; phase < 5; phase++) printf(" %.6f", totals[phase] / phase_index);
    puts("");
    return 0;
#else
#ifdef ROUND_TRIP_SHARED_MAPPING
    /* Held for the whole run: what a program that shares memory pays. */
    volatile char *shared = mmap(0, 65536, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
    if (shared == MAP_FAILED) return 4;
    shared[0] = 1;
#endif
    const int fd = open("/tmp/syscall-round-trip", O_RDWR | O_CREAT | O_EXCL, 0600);
    if (pid <= 0 || fd < 0 || write(fd, "k", 1) != 1 || run_batch(pid, fd, -1))
        return 1;

    for (int round = 0; round < rounds; round++) {
        for (int sample = 0; sample < 2; sample++) {
            int reads = (round + sample) % 2;
            struct timespec start, end;
            if (clock_gettime(CLOCK_MONOTONIC, &start) || run_batch(pid, fd, reads)
                || clock_gettime(CLOCK_MONOTONIC, &end)) return 2;
            printf("%s %.3f\n", reads ? "pread" : "getpid",
                   elapsed_us(start, end) / iterations);
        }
    }
    if (close(fd) || unlink("/tmp/syscall-round-trip")) return 3;
    return 0;
#endif
}
