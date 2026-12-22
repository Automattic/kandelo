/* vfork() around guest-local continuations. The child borrows this process's
 * memory but runs its own instance of the program, so what an instance keeps
 * for resuming must not reach the parent through that memory.
 *
 * The child resumes a continuation at a suspension the parent has not resumed
 * yet, before one that the parent has. The parent then goes round all of them
 * again: resuming at the wrong one would repeat or skip a step. A second
 * continuation calls vfork itself. */
#include "continuation.h"

#include <stdio.h>
#include <stdlib.h>
#include <sys/wait.h>
#include <unistd.h>

enum { STACK_SIZE = 64 * 1024 };
static long steps;

static void require(int condition)
{
    if (!condition)
        abort();
}

/* Not inlined, so that the vfork's frame outlives the child. */
__attribute__((noinline)) static void run_child(struct kandelo_continuation *resumed)
{
    pid_t child = vfork();
    if (child == 0) {
        if (resumed && kandelo_continuation_enter(resumed) != 1)
            _exit(1);
        _exit(0);
    }
    int status;
    require(child > 0 && waitpid(child, &status, 0) == child);
    require(WIFEXITED(status) && WEXITSTATUS(status) == 0);
}

/* Three suspensions, each its own call site. */
__attribute__((noinline)) static void rounds(void *argument)
{
    volatile int on_stack = *(int *)argument;
    for (;;) {
        steps = steps * 10 + 1;
        kandelo_continuation_suspend();
        steps = steps * 10 + 2;
        kandelo_continuation_suspend();
        steps = steps * 10 + 3;
        kandelo_continuation_suspend();
        require(on_stack == *(int *)argument);
    }
}

__attribute__((noinline)) static void vforks(void *argument)
{
    volatile int on_stack = *(int *)argument;
    run_child(NULL);
    kandelo_continuation_suspend();
    require(on_stack == *(int *)argument);
    run_child(NULL);
}

static struct kandelo_continuation *create(void (*body)(void *), int *value)
{
    char *stack = malloc(STACK_SIZE);
    struct kandelo_continuation *continuation =
        stack ? kandelo_continuation_create(stack, stack + STACK_SIZE, body, value) : NULL;
    require(continuation != NULL);
    return continuation;
}

int main(void)
{
    int value = 41;
    struct kandelo_continuation *continuation = create(rounds, &value);
    require(kandelo_continuation_enter(continuation) == 1 && steps == 1);
    require(kandelo_continuation_enter(continuation) == 1 && steps == 12);
    run_child(continuation);
    require(steps == 123);
    for (int i = 0; i < 6; i++)
        require(kandelo_continuation_enter(continuation) == 1);
    printf("steps %ld\n", steps);
    require(kandelo_continuation_destroy(continuation) == 0);

    continuation = create(vforks, &value);
    require(kandelo_continuation_enter(continuation) == 1);
    require(kandelo_continuation_enter(continuation) == 0);
    require(kandelo_continuation_destroy(continuation) == 0);
    puts("vfork inside ok");
    return 0;
}
