/*
 * sched_yield on the in-thread kernel (docs/in-thread-kernel.md). With no
 * argument:
 *
 * - 1000 calls return 0, and "yield_us" reports their mean time;
 * - a 20 ms SIGALRM timer ends a loop that does nothing but call
 *   sched_yield, so a caught signal reaches a thread whose calls never block;
 * - while four threads spin on sched_yield, the main thread makes 200 getrlimit
 *   calls, which the kernel Worker serves, so spinning threads leave the
 *   kernel lock to the kernel Worker; "spun_ms" reports how long they took.
 *
 * With "exit", a thread spins on sched_yield while main returns 0; with
 * "kill", main sends itself SIGTERM, whose default action ends the process,
 * while a thread spins. Either must end the process.
 *
 * Exits non-zero at the first wrong result. Used by
 * host/node/test/direct-syscall-glue.test.ts and
 * apps/browser-demos/test/direct-syscall-glue.spec.ts.
 */
#include <pthread.h>
#include <sched.h>
#include <signal.h>
#include <stdio.h>
#include <string.h>
#include <sys/resource.h>
#include <sys/time.h>
#include <time.h>
#include <unistd.h>

#define SPINNERS 4
#define LIMIT_CALLS 200

static volatile sig_atomic_t fired;
static volatile int stop;

static double now_ms(void)
{
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return ts.tv_sec * 1e3 + ts.tv_nsec / 1e6;
}

static void on_alarm(int sig)
{
    (void)sig;
    fired = 1;
}

static void *spin_until_stopped(void *arg)
{
    (void)arg;
    while (!stop)
        if (sched_yield() != 0) return (void *)1;
    return NULL;
}

static void *spin_forever(void *arg)
{
    (void)arg;
    for (;;) sched_yield();
    return NULL;
}

static int end_while_spinning(const char *how)
{
    pthread_t spinner;
    if (pthread_create(&spinner, NULL, spin_forever, NULL)) return 40;
    /* Let the thread reach its loop. */
    struct timespec pause = { 0, 50 * 1000 * 1000 };
    nanosleep(&pause, NULL);
    if (strcmp(how, "kill") == 0) {
        kill(getpid(), SIGTERM);
        nanosleep(&pause, NULL);
        return 41;
    }
    return 0;
}

int main(int argc, char **argv)
{
    if (argc > 1) return end_while_spinning(argv[1]);

    double first = now_ms();
    for (int i = 0; i < 1000; i++)
        if (sched_yield() != 0) return 10;
    double yield_us = now_ms() - first;

    struct sigaction sa;
    memset(&sa, 0, sizeof sa);
    sa.sa_handler = on_alarm;
    if (sigaction(SIGALRM, &sa, NULL)) return 11;
    struct itimerval timer = { { 0, 0 }, { 0, 20 * 1000 } };
    if (setitimer(ITIMER_REAL, &timer, NULL)) return 12;
    double started = now_ms();
    while (!fired) {
        if (sched_yield() != 0) return 13;
        if (now_ms() - started > 10000) return 14;
    }

    pthread_t spinners[SPINNERS];
    for (int i = 0; i < SPINNERS; i++)
        if (pthread_create(&spinners[i], NULL, spin_until_stopped, NULL)) return 20;
    started = now_ms();
    struct rlimit limit, again;
    if (getrlimit(RLIMIT_NOFILE, &limit)) return 21;
    for (int i = 1; i < LIMIT_CALLS; i++)
        if (getrlimit(RLIMIT_NOFILE, &again) || again.rlim_cur != limit.rlim_cur) return 21;
    double spun = now_ms() - started;
    stop = 1;
    void *result;
    for (int i = 0; i < SPINNERS; i++)
        if (pthread_join(spinners[i], &result) || result != NULL) return 22;
    /* A generous ceiling: only a kernel Worker shut out of the lock misses it. */
    if (spun > 10000) return 23;

    printf("ok\nyield_us %.2f\nspun_ms %.0f\n", yield_us, spun);
    return 0;
}
