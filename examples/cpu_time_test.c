/* CPU-time accounting: getrusage, times, clock and the CPU-time clocks.
 *
 * Kandelo estimates a thread's CPU time (docs/posix-status.md, "CPU time is
 * an estimate"): user time between syscalls, system time in the kernel,
 * nothing while parked in a blocking call. So spinning must add CPU time and
 * sleeping must not. The memory64 fixture is not fork-instrumented, so it
 * skips the fork/wait section. */
#include <errno.h>
#include <pthread.h>
#include <stdio.h>
#include <string.h>
#include <sys/resource.h>
#include <sys/times.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define SPIN_MS 200
#define SLEEP_MS 300

static long long ns_of(struct timespec ts)
{
    return (long long)ts.tv_sec * 1000000000LL + ts.tv_nsec;
}

static long long now_ns(clockid_t clock)
{
    struct timespec ts;
    if (clock_gettime(clock, &ts) != 0)
        return -1;
    return ns_of(ts);
}

static long long tv_ns(struct timeval tv)
{
    return (long long)tv.tv_sec * 1000000000LL + (long long)tv.tv_usec * 1000;
}

static long long rusage_ns(int who, long long *user, long long *system)
{
    struct rusage usage;
    memset(&usage, 0x5a, sizeof(usage));
    if (getrusage(who, &usage) != 0)
        return -1;
    if (usage.ru_utime.tv_usec < 0 || usage.ru_utime.tv_usec >= 1000000 ||
        usage.ru_stime.tv_usec < 0 || usage.ru_stime.tv_usec >= 1000000)
        return -1;
    *user = tv_ns(usage.ru_utime);
    *system = tv_ns(usage.ru_stime);
    return *user + *system;
}

/* Compute for `ms` of wall time, reading the clock only every so often. */
static void spin(int ms)
{
    volatile unsigned long sink = 0;
    long long end = now_ns(CLOCK_MONOTONIC) + (long long)ms * 1000000LL;
    do {
        for (int i = 0; i < 200000; i++)
            sink += (unsigned long)i;
    } while (now_ns(CLOCK_MONOTONIC) < end);
}

static int fail(const char *what, long long got)
{
    fprintf(stderr, "FAIL %s: %lld\n", what, got);
    return 1;
}

static void *spinner(void *arg)
{
    (void)arg;
    spin(SPIN_MS);
    return NULL;
}

int main(void)
{
    long long user0, system0, user1, system1;

    if (rusage_ns(RUSAGE_SELF, &user0, &system0) < 0)
        return fail("getrusage(RUSAGE_SELF) errno", errno);
    long long process0 = now_ns(CLOCK_PROCESS_CPUTIME_ID);
    long long thread0 = now_ns(CLOCK_THREAD_CPUTIME_ID);
    if (process0 < 0 || thread0 < 0)
        return fail("CPU clock errno", errno);

    /* Spinning adds about its wall time as user time. */
    spin(SPIN_MS);
    if (rusage_ns(RUSAGE_SELF, &user1, &system1) < 0)
        return fail("getrusage after spin errno", errno);
    if (user1 - user0 < SPIN_MS / 2 * 1000000LL)
        return fail("user ns added by a 200 ms spin", user1 - user0);
    long long process1 = now_ns(CLOCK_PROCESS_CPUTIME_ID);
    long long thread1 = now_ns(CLOCK_THREAD_CPUTIME_ID);
    if (process1 - process0 < SPIN_MS / 2 * 1000000LL)
        return fail("process clock ns added by a 200 ms spin", process1 - process0);
    if (thread1 - thread0 < SPIN_MS / 2 * 1000000LL)
        return fail("thread clock ns added by a 200 ms spin", thread1 - thread0);

    /* Sleeping adds almost nothing. */
    struct timespec nap = { 0, SLEEP_MS * 1000000L };
    long long before_sleep = now_ns(CLOCK_PROCESS_CPUTIME_ID);
    if (nanosleep(&nap, NULL) != 0)
        return fail("nanosleep errno", errno);
    long long slept = now_ns(CLOCK_PROCESS_CPUTIME_ID) - before_sleep;
    if (slept < 0 || slept > SLEEP_MS / 2 * 1000000LL)
        return fail("CPU ns added by a 300 ms sleep", slept);

    /* times() and clock() agree with getrusage at tick resolution. */
    struct tms tms;
    memset(&tms, 0x5a, sizeof(tms));
    clock_t ticks = times(&tms);
    if (ticks == (clock_t)-1 || ticks < 0)
        return fail("times() result", (long long)ticks);
    long hz = sysconf(_SC_CLK_TCK);
    if (hz != 100)
        return fail("_SC_CLK_TCK", hz);
    if ((long long)tms.tms_utime * (1000000000LL / hz) < SPIN_MS / 2 * 1000000LL)
        return fail("tms_utime ticks", (long long)tms.tms_utime);
    if (tms.tms_stime < 0 || tms.tms_cutime != 0 || tms.tms_cstime != 0)
        return fail("tms_stime/cutime/cstime", (long long)tms.tms_cutime);
    if (times(NULL) < 0)
        return fail("times(NULL)", errno);
    clock_t used = clock();
    if (used == (clock_t)-1 || (long long)used * (1000000000LL / CLOCKS_PER_SEC) < SPIN_MS / 2 * 1000000LL)
        return fail("clock()", (long long)used);

    /* A spinning thread's clock grows; the joining main thread's does not. */
    pthread_t thread;
    clockid_t thread_clock;
    if (pthread_create(&thread, NULL, spinner, NULL) != 0)
        return fail("pthread_create", errno);
    if (pthread_getcpuclockid(thread, &thread_clock) != 0)
        return fail("pthread_getcpuclockid", errno);
    long long main_before_join = now_ns(CLOCK_THREAD_CPUTIME_ID);
    struct timespec half = { 0, SPIN_MS / 2 * 1000000L };
    nanosleep(&half, NULL);
    long long other = now_ns(thread_clock);
    if (other < 0)
        return fail("clock_gettime(another thread's clock) errno", errno);
    if (pthread_join(thread, NULL) != 0)
        return fail("pthread_join", errno);
    long long main_join = now_ns(CLOCK_THREAD_CPUTIME_ID) - main_before_join;
    if (main_join > SPIN_MS / 2 * 1000000LL)
        return fail("main thread CPU ns while joining", main_join);
    long long user2, system2;
    if (rusage_ns(RUSAGE_SELF, &user2, &system2) < 0)
        return fail("getrusage after thread errno", errno);
    if (user2 - user1 < SPIN_MS / 2 * 1000000LL)
        return fail("process user ns kept from an exited thread", user2 - user1);

#if !defined(__wasm64__)
    {
        /* A reaped child's time reaches wait4 and RUSAGE_CHILDREN. */
        long long child_user, child_system;
        if (rusage_ns(RUSAGE_CHILDREN, &child_user, &child_system) < 0 || child_user != 0)
            return fail("RUSAGE_CHILDREN before any child", child_user);
        pid_t pid = fork();
        if (pid < 0)
            return fail("fork errno", errno);
        if (pid == 0) {
            long long own_user, own_system;
            /* A child starts at zero. */
            if (rusage_ns(RUSAGE_SELF, &own_user, &own_system) < 0 ||
                own_user > SPIN_MS / 2 * 1000000LL)
                _exit(3);
            spin(SPIN_MS);
            _exit(0);
        }
        int status = 0;
        struct rusage usage;
        if (wait4(pid, &status, 0, &usage) != pid || !WIFEXITED(status) ||
            WEXITSTATUS(status) != 0)
            return fail("wait4 child status", status);
        if (tv_ns(usage.ru_utime) < SPIN_MS / 2 * 1000000LL)
            return fail("wait4 child user ns", tv_ns(usage.ru_utime));
        if (rusage_ns(RUSAGE_CHILDREN, &child_user, &child_system) < 0 ||
            child_user < SPIN_MS / 2 * 1000000LL)
            return fail("RUSAGE_CHILDREN user ns after reaping", child_user);
        if (times(&tms) < 0 || (long long)tms.tms_cutime * (1000000000LL / hz) < SPIN_MS / 2 * 1000000LL)
            return fail("tms_cutime after reaping", (long long)tms.tms_cutime);
    }
#endif

    puts("PASS cpu time");
    return 0;
}
