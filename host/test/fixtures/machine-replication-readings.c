/*
 * Prints "ready", then reads one line of its standard input and prints
 * CLOCK_REALTIME and CLOCK_MONOTONIC in nanoseconds, eight bytes of
 * getrandom() and eight bytes of /dev/urandom. Returns 1 when a read
 * fails. host/test/machine-replication.test.ts freezes a recording machine
 * after "ready", lets it run on, and runs the copy in a new host with the
 * recorded replication log: the copy must print the readings of the
 * recording machine, not those of its own host.
 */
#include <fcntl.h>
#include <stdio.h>
#include <sys/random.h>
#include <time.h>
#include <unistd.h>

static void print_bytes(const unsigned char *bytes)
{
    for (int index = 0; index < 8; index++) printf("%02x", bytes[index]);
    printf("\n");
}

int main(void)
{
    char line[64];
    unsigned char bytes[8];
    struct timespec now;
    int urandom;

    setvbuf(stdout, NULL, _IOLBF, 0);
    printf("ready\n");
    if (read(0, line, sizeof line) <= 0) return 1;
    if (clock_gettime(CLOCK_REALTIME, &now) != 0) return 1;
    printf("%lld%09ld\n", (long long)now.tv_sec, now.tv_nsec);
    if (clock_gettime(CLOCK_MONOTONIC, &now) != 0) return 1;
    printf("%lld%09ld\n", (long long)now.tv_sec, now.tv_nsec);
    if (getrandom(bytes, sizeof bytes, 0) != sizeof bytes) return 1;
    print_bytes(bytes);
    urandom = open("/dev/urandom", O_RDONLY);
    if (urandom < 0 || read(urandom, bytes, sizeof bytes) != sizeof bytes) return 1;
    print_bytes(bytes);
    return 0;
}
