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
 *   condition variable, so every handoff waits on and wakes a futex;
 * - four threads wait on one condition variable and are woken by a
 *   broadcast, 50 times; musl requeues every woken waiter but the first from
 *   its predecessor's barrier onto the mutex (FUTEX_REQUEUE), so the
 *   requeues run directly too;
 * - a condition-variable wait with a 100 ms deadline times out;
 * - a thread blocked in pthread_cond_wait is cancelled;
 * - a signal sent to a thread that is computing, not in a call, runs its
 *   handler when the thread next waits on a futex. The main thread learns of
 *   it from a direct pipe read, so nothing else wakes the kernel Worker.
 *
 * Exits non-zero at the first wrong result. Used by
 * host/node/test/direct-syscall-glue.test.ts and
 * apps/browser-demos/test/direct-syscall-glue.spec.ts.
 */
#include <errno.h>
#include <pthread.h>
#include <signal.h>
#include <stdatomic.h>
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
static pthread_mutex_t forever_lock = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t never = PTHREAD_COND_INITIALIZER;
static int forever_ready[2];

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

#define GATHERED 4
#define BROADCASTS 50
static pthread_cond_t gathered = PTHREAD_COND_INITIALIZER, go = PTHREAD_COND_INITIALIZER;
static int waiting, generation, woken;

/* Wait for each broadcast with the other gathered threads. */
static void *gather(void *arg)
{
    (void)arg;
    if (pthread_mutex_lock(&lock)) return (void *)31;
    for (int seen = 0; seen < BROADCASTS; ) {
        waiting++;
        if (pthread_cond_signal(&gathered)) return (void *)32;
        while (generation == seen)
            if (pthread_cond_wait(&go, &lock)) return (void *)33;
        seen = generation;
        woken++;
    }
    if (pthread_mutex_unlock(&lock)) return (void *)34;
    return NULL;
}

static void unlock_forever(void *arg)
{
    (void)arg;
    pthread_mutex_unlock(&forever_lock);
}

/* Wait on a condition nobody signals: only cancellation ends it. */
static void *waits_forever(void *arg)
{
    (void)arg;
    char c = 'r';
    pthread_mutex_lock(&forever_lock);
    pthread_cleanup_push(unlock_forever, NULL);
    if (write(forever_ready[1], &c, 1) != 1) return (void *)10;
    for (;;) pthread_cond_wait(&never, &forever_lock);
    pthread_cleanup_pop(1);
    return (void *)11;
}

static atomic_int computing, signal_sent;
static int handled_pipe[2];

static void on_usr1(int sig)
{
    (void)sig;
    (void)!write(handled_pipe[1], "h", 1);
}

/* Take the signal while computing, then wait on a condition nobody signals. */
static void *computes_then_waits(void *arg)
{
    (void)arg;
    pthread_mutex_lock(&forever_lock);
    pthread_cleanup_push(unlock_forever, NULL);
    atomic_store(&computing, 1);
    while (!atomic_load(&signal_sent)) {}
    for (;;) pthread_cond_wait(&never, &forever_lock);
    pthread_cleanup_pop(1);
    return (void *)12;
}

static double now_ms(clockid_t clock)
{
    struct timespec ts;
    clock_gettime(clock, &ts);
    return ts.tv_sec * 1e3 + ts.tv_nsec / 1e6;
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

    /* Wake all the gathered waiters at once, once they all wait. */
    pthread_t gatherers[GATHERED];
    for (int i = 0; i < GATHERED; i++)
        if (pthread_create(&gatherers[i], NULL, gather, NULL)) return 35;
    if (pthread_mutex_lock(&lock)) return 36;
    for (int i = 1; i <= BROADCASTS; i++) {
        while (waiting != GATHERED)
            if (pthread_cond_wait(&gathered, &lock)) return 37;
        waiting = 0;
        generation = i;
        if (pthread_cond_broadcast(&go)) return 38;
    }
    if (pthread_mutex_unlock(&lock)) return 39;
    for (int i = 0; i < GATHERED; i++)
        if (pthread_join(gatherers[i], &result) || result != NULL) return 40;
    if (woken != GATHERED * BROADCASTS) return 41;

    /* A timed wait that nobody signals ends with ETIMEDOUT, on time. */
    struct timespec deadline;
    clock_gettime(CLOCK_REALTIME, &deadline);
    deadline.tv_nsec += 100 * 1000 * 1000;
    if (deadline.tv_nsec >= 1000 * 1000 * 1000) {
        deadline.tv_sec += 1;
        deadline.tv_nsec -= 1000 * 1000 * 1000;
    }
    double started = now_ms(CLOCK_MONOTONIC);
    pthread_mutex_lock(&lock);
    int timed = pthread_cond_timedwait(&turn_changed, &lock, &deadline);
    pthread_mutex_unlock(&lock);
    double waited = now_ms(CLOCK_MONOTONIC) - started;
    if (timed != ETIMEDOUT) return 24;
    if (waited < 90 || waited > 2000) return 25;

    /* Cancelling a thread blocked in pthread_cond_wait ends it. */
    pthread_t forever;
    if (pipe(forever_ready)) return 26;
    if (pthread_create(&forever, NULL, waits_forever, NULL)) return 27;
    if (read(forever_ready[0], &c, 1) != 1) return 28;
    nanosleep(&pause, NULL);
    if (pthread_cancel(forever)) return 29;
    if (pthread_join(forever, &result) || result != PTHREAD_CANCELED) return 30;

    /* A signal pending when a futex wait begins interrupts it. */
    struct sigaction action = { .sa_handler = on_usr1 };
    if (pipe(handled_pipe) || sigaction(SIGUSR1, &action, NULL)) return 42;
    if (pthread_create(&forever, NULL, computes_then_waits, NULL)) return 43;
    while (!atomic_load(&computing)) {}
    if (pthread_kill(forever, SIGUSR1)) return 44;
    atomic_store(&signal_sent, 1);
    if (read(handled_pipe[0], &c, 1) != 1) return 45;
    if (pthread_cancel(forever)) return 46;
    if (pthread_join(forever, &result) || result != PTHREAD_CANCELED) return 47;

    printf("ok\n");
    return 0;
}
