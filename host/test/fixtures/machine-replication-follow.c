/*
 * Prints "ready", then four times: reads one line of its standard input,
 * reads CLOCK_REALTIME and eight bytes of getrandom(), sleeps 20 ms, reads
 * CLOCK_MONOTONIC and prints the three readings on one line. Returns a
 * nonzero status when a read fails. host/test/machine-replication.test.ts
 * restores a copy of the machine in a second host while the machine runs,
 * and sends that host the replication log as the machine records it. The
 * program waits for its input between two rounds, so the copy reaches the
 * end of its log each time, and must print the lines of the machine.
 */
#include <stdio.h>
#include <sys/random.h>
#include <time.h>
#include <unistd.h>

#define ROUNDS 4

int main(void)
{
    char line[16];
    setvbuf(stdout, NULL, _IONBF, 0);
    puts("ready");
    for (int round = 0; round < ROUNDS; round++) {
        if (read(0, line, sizeof line) <= 0) return 1;
        struct timespec real, pause = {0, 20 * 1000 * 1000}, mono;
        unsigned char random[8];
        if (clock_gettime(CLOCK_REALTIME, &real) != 0) return 2;
        if (getrandom(random, sizeof random, 0) != (ssize_t)sizeof random) return 3;
        if (nanosleep(&pause, NULL) != 0) return 4;
        if (clock_gettime(CLOCK_MONOTONIC, &mono) != 0) return 5;
        printf("%lld.%09ld ", (long long)real.tv_sec, real.tv_nsec);
        for (size_t at = 0; at < sizeof random; at++) printf("%02x", random[at]);
        printf(" %lld.%09ld\n", (long long)mono.tv_sec, mono.tv_nsec);
    }
    return 0;
}
