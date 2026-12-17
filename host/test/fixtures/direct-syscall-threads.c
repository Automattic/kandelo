/*
 * Threaded probe for libc's direct syscall glue (docs/in-thread-kernel.md).
 * Each pthread Worker attaches its own in-thread kernel instance:
 *
 * - four threads call getpid() 1000 times each (the main thread calls it
 *   once), so the direct getpid count shows threads ran directly;
 * - the main thread and a thread ping-pong 200 times over two pipes, so
 *   threads block in a direct read and are woken by another thread's write;
 * - a thread blocked in a direct pipe read is cancelled, which must wake it
 *   and act on the cancellation (PTHREAD_CANCELED);
 * - two threads hand a token back and forth 200 times under a mutex and a
 *   condition variable, so every handoff wakes a futex waiter.
 *
 * Exits non-zero at the first wrong result. Used by
 * host/test/direct-syscall-glue.test.ts and
 * apps/browser-demos/test/direct-syscall-glue.spec.ts.
 */
#include <pthread.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <time.h>
#include <unistd.h>

#define SPINNERS 4
#define SPINS 1000
#define ROUNDS 200

static pid_t pid;
static int to_ponger[2], from_ponger[2];
static int blocked_ready[2], blocked_pipe[2];
static pthread_mutex_t lock = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t turn_changed = PTHREAD_COND_INITIALIZER;
static int turn;

static void *spinner(void *arg)
{
    (void)arg;
    for (int i = 0; i < SPINS; i++)
        if (getpid() != pid) return (void *)1;
    return NULL;
}

static void *ponger(void *arg)
{
    (void)arg;
    char buf[4];
    for (int i = 0; i < ROUNDS; i++) {
        if (read(to_ponger[0], buf, 4) != 4) return (void *)2;
        if (write(from_ponger[1], buf, 4) != 4) return (void *)3;
    }
    return NULL;
}

/* Wait for `me`'s turn, then pass it to the other side, ROUNDS times. */
static void *handoff(void *arg)
{
    int me = (int)(intptr_t)arg;
    for (int i = 0; i < ROUNDS; i++) {
        if (pthread_mutex_lock(&lock)) return (void *)6;
        while (turn != me)
            if (pthread_cond_wait(&turn_changed, &lock)) return (void *)7;
        turn = 1 - me;
        if (pthread_cond_broadcast(&turn_changed)) return (void *)8;
        if (pthread_mutex_unlock(&lock)) return (void *)9;
    }
    return NULL;
}

static void *blocked(void *arg)
{
    (void)arg;
    char c = 'r';
    if (write(blocked_ready[1], &c, 1) != 1) return (void *)4;
    /* Nothing is ever written: only cancellation ends this read. */
    (void)read(blocked_pipe[0], &c, 1);
    return (void *)5;
}

int main(void)
{
    pid = getpid();
    if (pipe(to_ponger) || pipe(from_ponger) || pipe(blocked_ready) || pipe(blocked_pipe))
        return 10;

    pthread_t spinners[SPINNERS], pong, block;
    for (int i = 0; i < SPINNERS; i++)
        if (pthread_create(&spinners[i], NULL, spinner, NULL)) return 11;
    if (pthread_create(&pong, NULL, ponger, NULL)) return 12;

    char buf[4];
    for (int i = 0; i < ROUNDS; i++) {
        if (write(to_ponger[1], "ping", 4) != 4) return 13;
        if (read(from_ponger[0], buf, 4) != 4 || memcmp(buf, "ping", 4) != 0) return 14;
    }

    void *result;
    for (int i = 0; i < SPINNERS; i++) {
        if (pthread_join(spinners[i], &result) || result != NULL) return 15;
    }
    if (pthread_join(pong, &result) || result != NULL) return 16;

    if (pthread_create(&block, NULL, blocked, NULL)) return 17;
    char c;
    if (read(blocked_ready[0], &c, 1) != 1) return 18;
    /* Give the thread time to enter its read and sleep. */
    struct timespec pause = { 0, 100 * 1000 * 1000 };
    nanosleep(&pause, NULL);
    if (pthread_cancel(block)) return 19;
    if (pthread_join(block, &result)) return 20;
    if (result != PTHREAD_CANCELED) return 21;

    pthread_t sides[2];
    for (int i = 0; i < 2; i++)
        if (pthread_create(&sides[i], NULL, handoff, (void *)(intptr_t)i)) return 22;
    for (int i = 0; i < 2; i++)
        if (pthread_join(sides[i], &result) || result != NULL) return 23;

    printf("ok\n");
    return 0;
}
