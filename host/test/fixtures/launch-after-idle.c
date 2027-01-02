/*
 * Times each way a program starts another Worker (fork, exec, posix_spawn and
 * pthread_create) after the computer has been idle for a while. WHY C: the
 * program must reach the calls the way a libc program does.
 *
 * Prints one line per operation: its name and three times in milliseconds.
 * "fork" is until fork returns in the parent, "places" the same for forks from
 * a function each of its own, for which the host has to get new code, "exec" until the new image
 * runs, "spawn" until the child has run and been reaped, and "thread" until
 * the new thread runs. Exits non-zero at the first failed call. Used by
 * apps/browser-demos/test/launch-after-idle.spec.ts, which runs it as
 * /bin/probe.
 */
#include <pthread.h>
#include <spawn.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

extern char **environ;

enum { ROUNDS = 3, IDLE_US = 1500 * 1000 };

static double now_ms(void)
{
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return ts.tv_sec * 1e3 + ts.tv_nsec / 1e6;
}

/* Returns 0 once `child` has exited with status 0. */
static int reap(pid_t child)
{
    int status;
    return waitpid(child, &status, 0) != child || !WIFEXITED(status) || WEXITSTATUS(status) != 0;
}

static void *record_start(void *arg)
{
    *(double *)arg = now_ms();
    return NULL;
}

/* Forks, each from a function of its own. */
#define PLACE(name) \
    static __attribute__((noinline)) pid_t name(void) { pid_t child = fork(); __asm__ volatile(""); return child; }
PLACE(here)
PLACE(there)
PLACE(elsewhere)

int main(int argc, char **argv)
{
    if (argc == 2 && strcmp(argv[1], "exit") == 0) return 0;
    if (argc == 3 && strcmp(argv[1], "since") == 0) {
        printf(" %.0f", now_ms() - strtod(argv[2], NULL));
        return 0;
    }

    double started;
    pid_t child;

    /* One fork, so many milliseconds after the program started. */
    if (argc == 3 && strcmp(argv[1], "first") == 0) {
        usleep(atoi(argv[2]) * 1000);
        started = now_ms();
        child = fork();
        if (child < 0) return 12;
        if (child == 0) _exit(0);
        printf("%.0f", now_ms() - started);
        return reap(child) ? 13 : 0;
    }

    printf("fork");
    for (int i = 0; i < ROUNDS; i++) {
        usleep(IDLE_US);
        fflush(stdout);
        started = now_ms();
        child = fork();
        if (child < 0) return 10;
        if (child == 0) _exit(0);
        printf(" %.0f", now_ms() - started);
        if (reap(child)) return 11;
    }

    pid_t (*const places[ROUNDS])(void) = { here, there, elsewhere };
    printf("\nplaces");
    for (int i = 0; i < ROUNDS; i++) {
        usleep(IDLE_US);
        fflush(stdout);
        started = now_ms();
        child = places[i]();
        if (child < 0) return 15;
        if (child == 0) _exit(0);
        printf(" %.0f", now_ms() - started);
        if (reap(child)) return 16;
    }

    printf("\nexec");
    for (int i = 0; i < ROUNDS; i++) {
        fflush(stdout);
        child = fork();
        if (child < 0) return 20;
        if (child == 0) {
            char since[32];
            usleep(IDLE_US);
            snprintf(since, sizeof since, "%.3f", now_ms());
            execl("/bin/probe", "probe", "since", since, (char *)NULL);
            _exit(21);
        }
        if (reap(child)) return 22;
    }

    printf("\nspawn");
    for (int i = 0; i < ROUNDS; i++) {
        char *const args[] = { "probe", "exit", NULL };
        usleep(IDLE_US);
        fflush(stdout);
        started = now_ms();
        if (posix_spawn(&child, "/bin/probe", NULL, NULL, args, environ)) return 30;
        if (reap(child)) return 31;
        printf(" %.0f", now_ms() - started);
    }

    printf("\nthread");
    for (int i = 0; i < ROUNDS; i++) {
        pthread_t thread;
        double running;
        usleep(IDLE_US);
        started = now_ms();
        if (pthread_create(&thread, NULL, record_start, &running)) return 40;
        if (pthread_join(thread, NULL)) return 41;
        printf(" %.0f", running - started);
    }
    printf("\n");
    return 0;
}
