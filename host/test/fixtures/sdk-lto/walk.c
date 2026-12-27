/* Middle frames of the program in main.c. */
#include "sdk-lto.h"

static int step(int value) { return value * 3; }
static int other_step(int value) { return value * 5; }

/* Called through a pointer, so its frame is found by its type. */
int (*volatile walk_step[2])(int) = {step, other_step};

int walk(visit_fn visit, int depth, int seed, int *is_child) {
    int here = walk_step[depth & 1](depth + seed);
    int below = depth ? walk(visit, depth - 1, seed, is_child) : visit(depth, seed, is_child);
    return here + below;
}

int walk_expected(int depth, int seed) {
    int sum = 7 * seed + 2;
    for (; depth >= 0; depth--) sum += (depth + seed) * ((depth & 1) ? 5 : 3);
    return sum;
}
