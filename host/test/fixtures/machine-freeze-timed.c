/*
 * Polls an empty pipe with a 3 second timeout and prints how long the poll
 * took. host/test/machine-freeze.test.ts freezes the machine during the
 * poll: the freeze ends the call, and the call that runs again must keep
 * its first deadline instead of starting the timeout again.
 */
#define _GNU_SOURCE
#include <poll.h>
#include <stdio.h>
#include <time.h>
#include <unistd.h>

static long long now_ms(void)
{
    struct timespec now;

    clock_gettime(CLOCK_MONOTONIC, &now);
    return now.tv_sec * 1000LL + now.tv_nsec / 1000000;
}

int main(void)
{
    int empty[2];
    struct pollfd fd;
    struct timespec timeout = { .tv_sec = 3 };
    long long start;
    int result;

    setvbuf(stdout, NULL, _IOLBF, 0);
    if (pipe(empty) != 0) return 1;
    fd = (struct pollfd){ .fd = empty[0], .events = POLLIN };
    printf("polling\n");
    start = now_ms();
    result = ppoll(&fd, 1, &timeout, NULL);
    printf("poll %d after %lld\n", result, now_ms() - start);
    return 0;
}
