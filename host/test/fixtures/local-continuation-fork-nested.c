/* fork() inside a continuation nested in another. The fork capture passes
 * through both dispatchers. In each process the inner continuation then
 * suspends to the outer body, and the outer body suspends to main: the
 * child's dispatcher frames exist only because the fork replay restored
 * them. Both processes later resume and finish both continuations. */
#include "continuation.h"

#include <stdio.h>
#include <stdlib.h>
#include <sys/wait.h>
#include <unistd.h>

enum { STACK_SIZE = 64 * 1024 };
static char *outer_stack;
static char *inner_stack;
static int inner_steps;
static int outer_steps;
static pid_t forked = -1;

static void require(int condition)
{
    if (!condition)
        abort();
}

__attribute__((noinline)) static void inner_body(void *argument)
{
    volatile int mark = *(int *)argument;
    inner_steps++;
    forked = fork();
    require(forked >= 0);
    inner_steps++;
    kandelo_continuation_suspend();
    require(mark == *(int *)argument);
    inner_steps++;
}

__attribute__((noinline)) static void outer_body(void *argument)
{
    volatile int mark = *(int *)argument;
    int inner_mark = mark + 1;
    struct kandelo_continuation *inner = kandelo_continuation_create(
        inner_stack, inner_stack + STACK_SIZE, inner_body, &inner_mark);
    require(inner != NULL);
    require(kandelo_continuation_enter(inner) == 1 && inner_steps == 2);
    outer_steps++;
    kandelo_continuation_suspend();
    require(mark == *(int *)argument);
    require(kandelo_continuation_enter(inner) == 0 && inner_steps == 3);
    require(kandelo_continuation_destroy(inner) == 0);
    outer_steps++;
}

int main(void)
{
    int value = 41;
    outer_stack = malloc(STACK_SIZE);
    inner_stack = malloc(STACK_SIZE);
    require(outer_stack && inner_stack);
    struct kandelo_continuation *outer = kandelo_continuation_create(
        outer_stack, outer_stack + STACK_SIZE, outer_body, &value);
    require(outer != NULL);
    require(kandelo_continuation_enter(outer) == 1 && outer_steps == 1);
    const int child = forked == 0;
    require(kandelo_continuation_enter(outer) == 0 && outer_steps == 2);
    require(kandelo_continuation_destroy(outer) == 0);
    if (child) {
        printf("child inner %d outer %d\n", inner_steps, outer_steps);
        fflush(stdout);
        _exit(0);
    }
    int status;
    require(waitpid(forked, &status, 0) == forked);
    require(WIFEXITED(status) && WEXITSTATUS(status) == 0);
    printf("parent inner %d outer %d\n", inner_steps, outer_steps);
    return 0;
}
