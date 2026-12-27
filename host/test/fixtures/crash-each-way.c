/*
 * Crashes in every way C code can, once in a program's main thread and once in
 * a thread of it whose main thread waits. Every crash must end the program: a
 * parent that waits for it would otherwise hang, as would its other threads.
 * The caller compares the lines; a program that lives on is a timeout there.
 */
#include <limits.h>
#include <pthread.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <sys/wait.h>
#include <unistd.h>

static volatile int zero = 0, one = 1, minus_one = -1, smallest = INT_MIN, sink;
static volatile float number;
static _Alignas(8) char bytes[16];

static __attribute__((noinline)) int deeper(volatile int *below) {
    volatile int here[2] = {*below + 1, 0};
    return deeper(here) + here[0];
}

static void bad_pointer(void) { sink = *(volatile int *)(uintptr_t)0xfffffff0u; }
static void unaligned_atomic(void) {
    char *volatile at = bytes + 1;
    sink = __atomic_load_n((int *)at, __ATOMIC_SEQ_CST);
}
static void stack_overflow(void) { sink = deeper(&zero); }
static void divide_by_zero(void) { sink = one / zero; }
static void smallest_by_minus_one(void) { sink = smallest / minus_one; }
static void nan_to_integer(void) {
    number = 0;
    sink = __builtin_wasm_trunc_s_i32_f32(number / number);
}
static void trap(void) { __builtin_trap(); }

static const struct { const char *name; void (*crash)(void); } ways[] = {
    {"bad pointer", bad_pointer},
    {"unaligned atomic", unaligned_atomic},
    {"stack overflow", stack_overflow},
    {"divide by zero", divide_by_zero},
    {"smallest integer / -1", smallest_by_minus_one},
    {"NaN to integer", nan_to_integer},
    {"trap", trap},
};

static void *crash_in_thread(void *way) {
    ways[(intptr_t)way].crash();
    return NULL;
}

int main(void) {
    for (int threaded = 0; threaded < 2; threaded++) {
        for (intptr_t way = 0; way < (intptr_t)(sizeof ways / sizeof *ways); way++) {
            pid_t child = fork();
            if (child == 0) {
                pthread_t thread;
                if (!threaded) ways[way].crash();
                else if (pthread_create(&thread, NULL, crash_in_thread, (void *)way) == 0)
                    for (;;) pause();
                _exit(1);
            }
            int status = 0;
            if (child < 0 || waitpid(child, &status, 0) != child) return 1;
            printf("%s, %s: ", threaded ? "thread" : "main", ways[way].name);
            if (WIFSIGNALED(status)) printf("signal %d\n", WTERMSIG(status));
            else printf("exit %d\n", WEXITSTATUS(status));
            fflush(stdout);
        }
    }
    return 0;
}
