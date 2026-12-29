/*
 * Arms a timer for two seconds, waits for SIGALRM and prints how long the
 * wait took: alarm() by default, timer_settime() with the argument "posix".
 * host/test/machine-restore.test.ts freezes the machine during the wait
 * and runs the copy in a new host, which must deliver the signal.
 *
 * With the argument "expired" the alarm expires before the freeze, and the
 * program prints how many signals it had 3.5 seconds after its start: the
 * new host must not deliver that alarm again.
 */
#include <signal.h>
#include <stdio.h>
#include <string.h>
#include <time.h>
#include <unistd.h>

static volatile sig_atomic_t fired;

static void on_alarm(int signo)
{
    (void)signo;
    fired++;
}

static long long now_ms(void)
{
    struct timespec now;

    clock_gettime(CLOCK_MONOTONIC, &now);
    return now.tv_sec * 1000LL + now.tv_nsec / 1000000;
}

int main(int argc, char **argv)
{
    struct sigaction action = { .sa_handler = on_alarm };
    long long start = now_ms();

    setvbuf(stdout, NULL, _IOLBF, 0);
    if (sigaction(SIGALRM, &action, NULL) != 0) return 1;
    if (argc > 1 && strcmp(argv[1], "expired") == 0) {
        alarm(1);
        while (!fired) pause();
        printf("armed\n");
        while (now_ms() - start < 3500) usleep(100000);
        printf("signals %d\n", (int)fired);
        return 0;
    }
    if (argc > 1 && strcmp(argv[1], "posix") == 0) {
        struct itimerspec value = { .it_value = { .tv_sec = 2 } };
        timer_t timer;
        if (timer_create(CLOCK_MONOTONIC, NULL, &timer) != 0) return 1;
        if (timer_settime(timer, 0, &value, NULL) != 0) return 1;
    } else {
        alarm(2);
    }
    printf("armed\n");
    while (!fired) pause();
    printf("signal after %lld\n", now_ms() - start);
    return 0;
}
