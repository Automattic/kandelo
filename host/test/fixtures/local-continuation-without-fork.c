/* A program that uses guest-local continuations and never forks. The SDK
 * driver must still hand it to the instrumenter unoptimized: Binaryen would
 * otherwise inline the provider's trapping dispatch placeholder. A shadow
 * stack variable checks that the continuation runs on its own stack, inside
 * the window the dispatcher publishes for it. */
#include "continuation.h"

#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>

enum { STACK_SIZE = 64 * 1024 };
static char *stack;
static int steps;

__attribute__((noinline)) static void body(void *argument)
{
    volatile char on_stack = 0;
    uintptr_t at = (uintptr_t)&on_stack;
    if (at < (uintptr_t)stack || at >= (uintptr_t)stack + STACK_SIZE)
        abort();
    steps += *(int *)argument;
    kandelo_continuation_suspend();
    steps += *(int *)argument;
}

int main(void)
{
    int increment = 1;
    stack = malloc(STACK_SIZE);
    struct kandelo_continuation *continuation =
        kandelo_continuation_create(stack, stack + STACK_SIZE, body, &increment);
    if (!stack || !continuation)
        return 1;
    int suspended = kandelo_continuation_enter(continuation);
    int finished = kandelo_continuation_enter(continuation);
    printf("enter %d %d steps %d\n", suspended, finished, steps);
    return kandelo_continuation_destroy(continuation) == 0 && suspended == 1 &&
        finished == 0 && steps == 2 ? 0 : 1;
}
