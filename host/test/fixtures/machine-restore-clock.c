/*
 * Prints CLOCK_MONOTONIC in milliseconds every five milliseconds, forever.
 * host/test/machine-restore.test.ts freezes the machine under it, waits,
 * runs the copy in a new host, and checks that the clock continues from
 * its last reading: the wait is not counted and no reading goes back.
 */
#include <stdio.h>
#include <time.h>

int main(void)
{
    setvbuf(stdout, NULL, _IOLBF, 0);
    for (;;) {
        struct timespec nap = { .tv_sec = 0, .tv_nsec = 5000000 };
        struct timespec now;
        clock_gettime(CLOCK_MONOTONIC, &now);
        printf("%lld\n", now.tv_sec * 1000LL + now.tv_nsec / 1000000);
        nanosleep(&nap, NULL);
    }
}
