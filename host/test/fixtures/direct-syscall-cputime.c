/*
 * CPU time across a blocking direct call (docs/in-thread-kernel.md): the
 * main thread reads a pipe that a second thread writes about 400 ms later.
 * With the direct glue the read sleeps in the main thread's own Worker; its
 * thread CPU clock must not count that wait, as it does not count a wait
 * parked on the channel. Prints "blocked_ms N cpu_ms M". Used by
 * host/node/test/direct-syscall-glue.test.ts and
 * apps/browser-demos/test/direct-syscall-glue.spec.ts.
 */
#include <pthread.h>
#include <stdio.h>
#include <time.h>
#include <unistd.h>

static int p[2];

static double ms(clockid_t clock)
{
    struct timespec ts;
    clock_gettime(clock, &ts);
    return ts.tv_sec * 1e3 + ts.tv_nsec / 1e6;
}

static void *writer(void *arg)
{
    (void)arg;
    struct timespec delay = { 0, 400 * 1000 * 1000 };
    nanosleep(&delay, NULL);
    if (write(p[1], "x", 1) != 1) return (void *)1;
    return NULL;
}

int main(void)
{
    if (pipe(p) != 0) return 10;
    pthread_t thread;
    if (pthread_create(&thread, NULL, writer, NULL) != 0) return 11;
    double cpu0 = ms(CLOCK_THREAD_CPUTIME_ID), wall0 = ms(CLOCK_MONOTONIC);
    char byte;
    if (read(p[0], &byte, 1) != 1) return 12;
    double cpu1 = ms(CLOCK_THREAD_CPUTIME_ID), wall1 = ms(CLOCK_MONOTONIC);
    void *result;
    if (pthread_join(thread, &result) != 0 || result != NULL) return 13;
    printf("blocked_ms %.0f cpu_ms %.0f\n", wall1 - wall0, cpu1 - cpu0);
    return 0;
}
