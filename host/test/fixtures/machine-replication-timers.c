/*
 * Prints "ready", then reads one line of its standard input and forks four
 * children. Each child waits for time to pass in its own way, again and
 * again, and writes its letter to one pipe after each wait: `a` sleeps
 * (nanosleep), `b` polls nothing with a timeout, `c` waits for the signal of
 * an interval timer (setitimer, SIGALRM), `d` reads a timerfd. The program
 * then prints the bytes of the pipe: the order in which the waits ended.
 * Returns 1 when a call fails. host/test/machine-replication.test.ts runs
 * the copy in a new host with the recorded replication log: the copy must
 * print the order of the recording machine, which the timers of the
 * recording host decided.
 */
#include <poll.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <sys/time.h>
#include <sys/timerfd.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define WAITS 40
#define WAITERS 4

static int ends[2];
static int start[2];

static void caught(int signal) { (void)signal; }

static int sleeps(void)
{
    struct timespec length = { 0, 1000000 };
    return nanosleep(&length, NULL);
}

static int polls(void) { return poll(NULL, 0, 2); }

static int pauses(void)
{
    static int armed;
    struct itimerval every = { { 0, 3000 }, { 0, 3000 } };
    sigset_t none;

    if (!armed) {
        struct sigaction action = { .sa_handler = caught };
        if (sigaction(SIGALRM, &action, NULL) != 0 || setitimer(ITIMER_REAL, &every, NULL) != 0) return -1;
        armed = 1;
    }
    sigemptyset(&none);
    sigsuspend(&none);
    return 0;
}

static int reads(void)
{
    static int timer = -1;
    struct itimerspec every = { { 0, 2500000 }, { 0, 2500000 } };
    uint64_t expiries;

    if (timer < 0) {
        timer = timerfd_create(CLOCK_MONOTONIC, 0);
        if (timer < 0 || timerfd_settime(timer, 0, &every, NULL) != 0) return -1;
    }
    return read(timer, &expiries, sizeof expiries) == sizeof expiries ? 0 : -1;
}

static pid_t waiter(char letter, int (*wait_once)(void))
{
    char go;
    pid_t child = fork();

    if (child != 0) return child;
    if (read(start[0], &go, 1) != 1) _exit(1);
    for (int index = 0; index < WAITS; index++) {
        if (wait_once() != 0 || write(ends[1], &letter, 1) != 1) _exit(1);
    }
    _exit(0);
}

int main(void)
{
    char line[64];
    char order[WAITERS * WAITS + 1] = { 0 };
    int status;

    setvbuf(stdout, NULL, _IOLBF, 0);
    if (pipe(ends) != 0 || pipe(start) != 0) return 1;
    printf("ready\n");
    if (read(0, line, sizeof line) <= 0) return 1;
    if (waiter('a', sleeps) < 0 || waiter('b', polls) < 0 || waiter('c', pauses) < 0 || waiter('d', reads) < 0) return 1;
    if (write(start[1], "go!!", WAITERS) != WAITERS) return 1;
    for (int child = 0; child < WAITERS; child++) {
        if (wait(&status) < 0 || !WIFEXITED(status) || WEXITSTATUS(status) != 0) return 1;
    }
    if (read(ends[0], order, WAITERS * WAITS) != WAITERS * WAITS) return 1;
    printf("%s\n", order);
    return 0;
}
