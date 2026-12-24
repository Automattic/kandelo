/* Tail calls in a resumed function whose callers are still saved. The callee
 * takes over the function's frame, so what it returns, throws or saves next
 * must reach the saved caller. `chooses` has several tail calls, one through
 * a table, and which one runs is decided after the resume.
 *
 * Built with -mtail-call; `musttail` keeps the calls whatever the
 * optimization level. */
#include "continuation.h"

#include <setjmp.h>
#include <stdio.h>
#include <stdlib.h>

#define NOINLINE __attribute__((noinline))
#define TAIL __attribute__((musttail)) return

static jmp_buf target;
static volatile int calls;

NOINLINE static long long returns(int kind, long long value)
{
    calls++;
    return value + kind;
}

NOINLINE static long long suspends(int kind, long long value)
{
    calls++;
    kandelo_continuation_suspend();
    kandelo_continuation_suspend();
    return value * 2 + kind;
}

NOINLINE static long long throws(int kind, long long value)
{
    calls++;
    longjmp(target, (int)value + kind);
}

static long long (*volatile table[])(int, long long) = { returns, suspends };

NOINLINE static long long chooses(int kind, long long value)
{
    kandelo_continuation_suspend();
    switch (kind) {
    case 0:
        TAIL returns(kind, value + 1);
    case 1:
        TAIL suspends(kind, value + 2);
    case 2:
        TAIL throws(kind, value + 3);
    default:
        TAIL table[kind - 3](kind, value + 4);
    }
}

NOINLINE static long long calls_it(int kind, long long value)
{
    long long result = chooses(kind, value);
    calls++;
    return result + 1000;
}

NOINLINE static long long catches(int kind, long long value)
{
    int thrown = setjmp(target);
    if (thrown)
        return -thrown;
    return calls_it(kind, value) + 10000;
}

static void body(void *results)
{
    for (int kind = 0; kind < 5; kind++)
        ((long long *)results)[kind] = catches(kind, 100);
}

int main(void)
{
    enum { STACK_SIZE = 64 * 1024 };
    char *stack = malloc(STACK_SIZE);
    long long results[5] = { 0 };
    int suspended = 0;
    struct kandelo_continuation *continuation =
        kandelo_continuation_create(stack, stack + STACK_SIZE, body, results);
    if (!stack || !continuation)
        return 1;
    while (kandelo_continuation_enter(continuation) == 1)
        suspended++;
    printf("%lld %lld %lld %lld %lld calls %d suspends %d\n", results[0], results[1],
        results[2], results[3], results[4], calls, suspended);
    return kandelo_continuation_destroy(continuation);
}
