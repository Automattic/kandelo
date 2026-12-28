/*
 * Prints a counter once a millisecond, forever, with a second thread doing
 * the same on its own counter. With the argument "spin" a third thread
 * computes without a syscall, so it never reaches a freeze.
 * host/test/machine-freeze.test.ts freezes and thaws the machine under it
 * and checks that no count is lost, repeated or printed while frozen.
 */
#include <pthread.h>
#include <stdio.h>
#include <string.h>
#include <time.h>

static void tick(const char *name)
{
    for (unsigned count = 0;; count++) {
        struct timespec nap = { .tv_sec = 0, .tv_nsec = 1000000 };
        printf("%s %u\n", name, count);
        nanosleep(&nap, NULL);
    }
}

static void *worker(void *unused)
{
    (void)unused;
    tick("worker");
    return NULL;
}

static void *spin(void *unused)
{
    (void)unused;
    for (volatile unsigned long turns = 0;; turns++) {}
    return NULL;
}

int main(int argc, char **argv)
{
    pthread_t thread;

    setvbuf(stdout, NULL, _IOLBF, 0);
    if (pthread_create(&thread, NULL, worker, NULL) != 0) return 1;
    if (argc > 1 && strcmp(argv[1], "spin") == 0
        && pthread_create(&thread, NULL, spin, NULL) != 0) return 1;
    tick("main");
}
