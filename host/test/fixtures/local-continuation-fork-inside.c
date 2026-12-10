/* fork() from inside a running guest-local continuation. Both processes
 * keep the continuation: each resumes and suspends it again afterwards and
 * sees the continuation's own stack (a shadow-stack local and a deeper
 * frame) survive the fork and later suspensions. */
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

__attribute__((noinline)) static pid_t fork_deeper(int depth)
{
    volatile int on_stack = depth;
    pid_t child = depth ? fork_deeper(depth - 1) : fork();
    require(on_stack == depth);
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
    steps++;
    kandelo_continuation_suspend();
    steps++;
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
    require(kandelo_continuation_enter(continuation) == 1 && steps == 2);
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
