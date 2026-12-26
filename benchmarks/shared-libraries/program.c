/* A program that uses the generated library. PROGRAM tells two apart. */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

extern int fn_0(int, int), fn_1(int, int), fn_2(int, int), fn_3(int, int);
extern int library_leaf(int, int), library_callback(int (*)(int, int), int), library_internal(int);
extern int library_value;

__attribute__((noinline)) static int local_leaf(int a, int b)
{
    __asm__ volatile ("");
    return a + b;
}

static double now(void)
{
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec * 1e3 + t.tv_nsec / 1e6;
}

int main(int argc, char **argv)
{
    const char *mode = argc > 1 ? argv[1] : "start";
    int value = fn_0(argc, 8) + fn_1(argc, 8) + fn_2(argc, 8) + fn_3(argc, 8) + PROGRAM;
    printf("ready %d\n", value);
    fflush(stdout);
    if (!strcmp(mode, "hold")) {
        for (;;) sleep(3600);
    } else if (!strcmp(mode, "fork")) {
        int count = atoi(argv[2]);
        for (int i = 0; i < count; ++i) {
            double start = now();
            int ends[2];
            if (pipe(ends)) return 1;
            pid_t pid = fork();
            if (pid < 0) return 1;
            if (pid == 0) {
                char byte = library_leaf(1, 1);
                write(ends[1], &byte, 1);
                _exit(0);
            }
            char byte;
            read(ends[0], &byte, 1);
            double running = now();
            waitpid(pid, 0, 0);
            close(ends[0]);
            close(ends[1]);
            printf("fork %.3f %.3f\n", running - start, now() - start);
        }
    } else if (!strcmp(mode, "call")) {
        int count = atoi(argv[2]);
        /* Several rounds: the last ones run each engine's optimized code. */
        for (int round = 0; round < 6; ++round) {
            double t0 = now();
            int a = 0;
            for (int i = 0; i < count; ++i) a = library_leaf(a, i);
            double t1 = now();
            for (int i = 0; i < count; ++i) a = local_leaf(a, i);
            double t2 = now();
            a += library_callback(local_leaf, count);
            double t3 = now();
            a += library_internal(count);
            double t4 = now();
            for (int i = 0; i < count; ++i) { library_value += i; __asm__ volatile ("" ::: "memory"); }
            double t5 = now();
            printf("call %.3f %.3f %.3f %.3f %.3f %d\n",
                   t1 - t0, t2 - t1, t3 - t2, t4 - t3, t5 - t4, a & 1);
        }
    }
    return 0;
}
