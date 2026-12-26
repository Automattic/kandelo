/* The innermost frames of the program in main.c: the one that forks. */
#include <setjmp.h>
#include <unistd.h>

#include "sdk-lto.h"

static int step(int value) { return value * 7; }
static int (*volatile visit_step)(int) = step;

static int fork_here(int *is_child) {
    pid_t child = fork();
    if (child < 0) return -1000;
    *is_child = child == 0;
    return 2;
}

static int visit(int depth, int seed, int *is_child) {
    int own = visit_step(seed);
    return own + fork_here(is_child) + depth;
}

static int never(int depth, int seed, int *is_child) {
    (void)is_child;
    return depth - seed;
}

visit_fn visitor(int seed) { return seed > 0 ? visit : never; }

_Noreturn void jump(jmp_buf env, int value) { longjmp(env, value); }
void leave(jmp_buf env, int value) { jump(env, value); }
