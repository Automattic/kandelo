/* fork() from inside a running guest-local continuation. Both processes
 * keep the continuation: each resumes and suspends it again afterwards and
 * sees the continuation's own stack (a shadow-stack local and a deeper
 * frame) survive the fork and later suspensions. A frame outside the
 * continuation holds more operands than its wasm locals keep, so saving it
 * moves the stack pointer while the fork passes from one stack to the other.
 * With LARGE, the functions inside are so large that Kandelo generates the
 * code that resumes their frames apart from that of the frames around them. */
#include "continuation.h"

#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/wait.h>
#include <unistd.h>

enum { STACK_SIZE = 64 * 1024 };
static char *stack;
static int steps;
static pid_t forked = -1;

static void require(int condition)
{
    if (!condition)
        abort();
}

#ifdef LARGE
static volatile unsigned mixed;
#define STEP mixed = mixed * 2654435761u + 12345;
#define STEPS_8 STEP STEP STEP STEP STEP STEP STEP STEP
#define STEPS_64 STEPS_8 STEPS_8 STEPS_8 STEPS_8 STEPS_8 STEPS_8 STEPS_8 STEPS_8
#define STEPS_512 STEPS_64 STEPS_64 STEPS_64 STEPS_64 STEPS_64 STEPS_64 STEPS_64 STEPS_64
#define GROW() do { STEPS_512 STEPS_512 STEPS_512 STEPS_512 } while (0)
#else
#define GROW() do { } while (0)
#endif

__attribute__((noinline)) static pid_t fork_deeper(int depth)
{
    volatile int on_stack = depth;
    pid_t child = depth ? fork_deeper(depth - 1) : fork();
    require(on_stack == depth);
    GROW();
    return child;
}

__attribute__((noinline)) static void body(void *argument)
{
    volatile int on_stack = *(int *)argument;
    uintptr_t at = (uintptr_t)&on_stack;
    require(at >= (uintptr_t)stack && at < (uintptr_t)stack + STACK_SIZE);
    steps++;
    kandelo_continuation_suspend();
    forked = fork_deeper(3);
    require(forked >= 0);
    steps++;
    kandelo_continuation_suspend();
    require(on_stack == *(int *)argument);
    GROW();
    steps++;
    kandelo_continuation_suspend();
    steps++;
}

#define LONGS(a, b, c, d, e) \
    long long a, long long b, long long c, long long d, long long e
#define FIVE one, one, one, one, one

static volatile long long one = 1;

__attribute__((noinline)) static int last_of_many(
    LONGS(a0, a1, a2, a3, a4),
    LONGS(b0, b1, b2, b3, b4),
    LONGS(c0, c1, c2, c3, c4),
    LONGS(d0, d1, d2, d3, d4),
    LONGS(e0, e1, e2, e3, e4),
    LONGS(f0, f1, f2, f3, f4),
    LONGS(g0, g1, g2, g3, g4),
    LONGS(h0, h1, h2, h3, h4), int last)
{
    long long sum = a0 + a1 + a2 + a3 + a4 +
        b0 + b1 + b2 + b3 + b4 +
        c0 + c1 + c2 + c3 + c4 +
        d0 + d1 + d2 + d3 + d4 +
        e0 + e1 + e2 + e3 + e4 +
        f0 + f1 + f2 + f3 + f4 +
        g0 + g1 + g2 + g3 + g4 +
        h0 + h1 + h2 + h3 + h4;
    return sum == 40 ? last : -1;
}

/* Volatile reads happen in order, so all forty stay live across the enter. */
__attribute__((noinline)) static int enter_holding_operands(
    struct kandelo_continuation *continuation)
{
    return last_of_many(FIVE, FIVE, FIVE, FIVE, FIVE, FIVE, FIVE, FIVE,
        kandelo_continuation_enter(continuation));
}

int main(void)
{
    int value = 41;
    stack = malloc(STACK_SIZE);
    struct kandelo_continuation *continuation =
        kandelo_continuation_create(stack, stack + STACK_SIZE, body, &value);
    require(stack && continuation);
    require(kandelo_continuation_enter(continuation) == 1 && steps == 1);
    // The continuation forks, then suspends in both processes.
    require(enter_holding_operands(continuation) == 1 && steps == 2);
    const int child = forked == 0;
    require(kandelo_continuation_enter(continuation) == 1 && steps == 3);
    require(kandelo_continuation_enter(continuation) == 0 && steps == 4);
    require(kandelo_continuation_destroy(continuation) == 0);
    if (child) {
        printf("child steps %d\n", steps);
        fflush(stdout);
        _exit(0);
    }
    int status;
    require(waitpid(forked, &status, 0) == forked);
    require(WIFEXITED(status) && WEXITSTATUS(status) == 0);
    printf("parent steps %d\n", steps);
    return 0;
}
