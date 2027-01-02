/*
 * nanosleep and clock_nanosleep on the in-thread kernel
 * (docs/in-thread-kernel.md). WHY C: the program must reach the calls the way
 * a libc program does. With no argument:
 *
 * - 200 sleeps of 200 us never end early; "sleep_us" reports their mean time;
 * - a caught signal ends a sleep with EINTR under SA_RESTART and stores the
 *   unslept time in `rem`; an unwritable `rem` is EFAULT;
 * - an ignored signal does not end a sleep;
 * - a sleep uses no CPU time;
 * - a thread that attaches a System V segment during another thread's sleep,
 *   which takes the process off the direct path, does not lengthen that sleep;
 * - a sleep stopped and continued before its deadline ends at the deadline it
 *   had, with success; one continued after it ends when it is continued;
 * - a default-action signal ends a process whose only thread sleeps.
 *
 * With "exit", main returns while a thread sleeps for a minute. With "exec",
 * main execs /bin/exec-child while one does.
 *
 * Exits non-zero, naming the case, at the first wrong result. Used by
 * host/test/direct-syscall-glue.test.ts and
 * apps/browser-demos/test/direct-syscall-glue.spec.ts.
 */
#define _GNU_SOURCE
#include <errno.h>
#include <pthread.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ipc.h>
#include <sys/shm.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static volatile sig_atomic_t caught;

static double clock_ms(clockid_t clock)
{
    struct timespec ts;
    clock_gettime(clock, &ts);
    return ts.tv_sec * 1e3 + ts.tv_nsec / 1e6;
}

static double now_ms(void) { return clock_ms(CLOCK_MONOTONIC); }

/* WHY whole nanoseconds: two times in milliseconds that are exactly 200 us
 * apart can differ by less than 0.2 as doubles. */
static int64_t now_ns(void)
{
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return ts.tv_sec * INT64_C(1000000000) + ts.tv_nsec;
}

static struct timespec ms(long count)
{
    struct timespec ts = { count / 1000, (count % 1000) * 1000000L };
    return ts;
}

static int fail(int code, const char *what, double value)
{
    fprintf(stderr, "%s: %.3f (errno %d)\n", what, value, errno);
    return code;
}

static void on_signal(int sig)
{
    (void)sig;
    caught++;
}

struct kick {
    pthread_t target;
    int sig;
};

static void *kick_after_100ms(void *arg)
{
    struct kick *kick = arg;
    struct timespec wait = ms(100);
    nanosleep(&wait, NULL);
    pthread_kill(kick->target, kick->sig);
    return NULL;
}

static void *attach_shared_after_100ms(void *arg)
{
    struct timespec wait = ms(100);
    nanosleep(&wait, NULL);
    int segment = shmget(IPC_PRIVATE, 65536, IPC_CREAT | 0600);
    *(void **)arg = segment < 0 ? (void *)-1 : shmat(segment, NULL, 0);
    if (segment >= 0) shmctl(segment, IPC_RMID, NULL);
    return NULL;
}

static void *sleep_a_minute(void *arg)
{
    struct timespec minute = { 60, 0 };
    (void)arg;
    nanosleep(&minute, NULL);
    return NULL;
}

/* A child that sleeps `length` ms, stopped at 100 ms and continued at
 * `resume` ms. Stores how long its sleep took; returns 0 if it succeeded. */
static int stopped_sleep(long length, long resume, double *elapsed)
{
    int report[2];
    if (pipe(report)) return 1;
    pid_t child = fork();
    if (child < 0) return 2;
    if (child == 0) {
        struct timespec request = ms(length);
        double started = now_ms();
        int result = nanosleep(&request, NULL);
        double took = now_ms() - started;
        if (write(report[1], &took, sizeof took) != sizeof took) _exit(3);
        _exit(result == 0 ? 0 : 4);
    }
    struct timespec before = ms(100), stopped = ms(resume - 100);
    int status;
    nanosleep(&before, NULL);
    if (kill(child, SIGSTOP)) return 5;
    if (waitpid(child, &status, WUNTRACED) != child || !WIFSTOPPED(status)) return 6;
    nanosleep(&stopped, NULL);
    if (kill(child, SIGCONT)) return 7;
    if (read(report[0], elapsed, sizeof *elapsed) != sizeof *elapsed) return 8;
    if (waitpid(child, &status, 0) != child || !WIFEXITED(status)) return 9;
    close(report[0]);
    close(report[1]);
    return WEXITSTATUS(status);
}

int main(int argc, char **argv)
{
    pthread_t thread;
    if (argc > 1) {
        struct timespec settle = ms(50);
        if (pthread_create(&thread, NULL, sleep_a_minute, NULL)) return 10;
        nanosleep(&settle, NULL);
        if (strcmp(argv[1], "exec") == 0) {
            char *const args[] = { "exec-child", NULL };
            execv("/bin/exec-child", args);
            return 11;
        }
        return 0;
    }

    struct timespec request = { 0, 200 * 1000 };
    double started = now_ms();
    for (int i = 0; i < 200; i++) {
        int64_t before = now_ns();
        if (nanosleep(&request, NULL)) return fail(20, "short sleep", i);
        int64_t took = now_ns() - before;
        if (took < request.tv_nsec) return fail(21, "short sleep ended early", took / 1e6);
    }
    double sleep_us = (now_ms() - started) * 1e3 / 200;

    struct sigaction action;
    memset(&action, 0, sizeof action);
    action.sa_handler = on_signal;
    action.sa_flags = SA_RESTART;
    sigaction(SIGUSR1, &action, NULL);
    struct kick kick = { pthread_self(), SIGUSR1 };
    struct timespec rem = { -1, -1 };
    request = ms(2000);
    if (pthread_create(&thread, NULL, kick_after_100ms, &kick)) return 30;
    int result = nanosleep(&request, &rem);
    int error = errno;
    pthread_join(thread, NULL);
    double left = rem.tv_sec * 1e3 + rem.tv_nsec / 1e6;
    if (result != -1 || error != EINTR) return fail(31, "caught signal", result);
    if (caught != 1) return fail(32, "handler runs", caught);
    if (left < 1000 || left > 1950) return fail(33, "rem", left);

    /* The last bytes of the address space: `rem` cannot be stored there. */
    struct timespec *unwritable = (struct timespec *)(uintptr_t)0xfffffff0u;
    if (pthread_create(&thread, NULL, kick_after_100ms, &kick)) return 34;
    long raw = syscall(SYS_nanosleep, &request, unwritable);
    error = errno;
    pthread_join(thread, NULL);
    if (raw != -1 || error != EFAULT) return fail(35, "unwritable rem", raw);

    signal(SIGUSR2, SIG_IGN);
    kick.sig = SIGUSR2;
    request = ms(300);
    if (pthread_create(&thread, NULL, kick_after_100ms, &kick)) return 40;
    started = now_ms();
    result = nanosleep(&request, NULL);
    double took = now_ms() - started;
    pthread_join(thread, NULL);
    if (result != 0 || took < 300) return fail(41, "ignored signal", took);

    double cpu = clock_ms(CLOCK_THREAD_CPUTIME_ID);
    if (nanosleep(&request, NULL)) return 50;
    cpu = clock_ms(CLOCK_THREAD_CPUTIME_ID) - cpu;
    if (cpu > 100) return fail(51, "cpu time asleep", cpu);

    void *attached = (void *)-1;
    request = ms(800);
    if (pthread_create(&thread, NULL, attach_shared_after_100ms, &attached)) return 60;
    started = now_ms();
    result = nanosleep(&request, NULL);
    took = now_ms() - started;
    pthread_join(thread, NULL);
    if (attached == (void *)-1) return 61;
    if (result != 0 || took < 800) return fail(62, "sleep with a new shared segment", took);
    /* Restarted when the segment appeared, it would take 900 ms or more. */
    if (took > 880) return fail(63, "sleep lengthened by a shared segment", took);
    shmdt(attached);

    result = stopped_sleep(1500, 1000, &took);
    if (result != 0) return fail(70, "stopped sleep", result);
    /* Restarted at the stop or the continue, it would take 1600 or 2500 ms. */
    if (took < 1500 || took > 1590) return fail(71, "stopped sleep's length", took);
    result = stopped_sleep(300, 800, &took);
    if (result != 0) return fail(72, "sleep stopped past its deadline", result);
    if (took < 780 || took > 1050) return fail(73, "length of a sleep stopped past its deadline", took);

    pid_t child = fork();
    if (child < 0) return 80;
    if (child == 0) {
        sleep_a_minute(NULL);
        _exit(1);
    }
    request = ms(100);
    nanosleep(&request, NULL);
    kill(child, SIGTERM);
    int status;
    if (waitpid(child, &status, 0) != child) return 81;
    if (!WIFSIGNALED(status) || WTERMSIG(status) != SIGTERM) return fail(82, "SIGTERM", status);

    printf("ok\nsleep_us %.0f\n", sleep_us);
    return 0;
}
