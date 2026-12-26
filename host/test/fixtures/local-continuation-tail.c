/* Continuations that suspend in a tail call, which leaves the caller no
 * frame to save. `tail_suspend` has no other call, so its first suspend saves
 * nothing at all. `suspend_twice` saves a frame, and then none. With FORKS
 * the program can fork, and a child resumes its own copy as well.
 *
 * Built with -mtail-call. The entries are assembly so that they contain the
 * tail call whatever the compiler does with C. */
#include "continuation.h"

#include <stdio.h>
#include <stdlib.h>
#include <sys/wait.h>
#include <unistd.h>

enum { STACK_SIZE = 64 * 1024 };
static int steps;

__attribute__((used)) static void count(void) { steps++; }

void tail_suspend(void *);
void suspend_twice(void *);
__asm__(
    ".functype kandelo_continuation_suspend () -> ()\n"
    ".functype count () -> ()\n"
    ".section .text.tail_suspend,\"\",@\n"
    ".globl tail_suspend\n"
    ".type tail_suspend,@function\n"
    "tail_suspend:\n"
    ".functype tail_suspend (i32) -> ()\n"
    "return_call kandelo_continuation_suspend\n"
    "end_function\n"
    ".section .text.suspend_twice,\"\",@\n"
    ".globl suspend_twice\n"
    ".type suspend_twice,@function\n"
    "suspend_twice:\n"
    ".functype suspend_twice (i32) -> ()\n"
    "call kandelo_continuation_suspend\n"
    "call count\n"
    "return_call kandelo_continuation_suspend\n"
    "end_function\n"
);

static void finish(const char *who, struct kandelo_continuation *once,
    struct kandelo_continuation *twice)
{
    int tail = kandelo_continuation_enter(once);
    int again = kandelo_continuation_enter(twice);
    int last = kandelo_continuation_enter(twice);
    printf("%s %d %d %d steps %d\n", who, tail, again, last, steps);
    fflush(stdout);
    if (kandelo_continuation_destroy(once) || kandelo_continuation_destroy(twice))
        abort();
}

int main(void)
{
    char *stacks = malloc(2 * STACK_SIZE);
    struct kandelo_continuation *once = kandelo_continuation_create(
        stacks, stacks + STACK_SIZE, tail_suspend, NULL);
    struct kandelo_continuation *twice = kandelo_continuation_create(
        stacks + STACK_SIZE, stacks + 2 * STACK_SIZE, suspend_twice, NULL);
    if (!stacks || !once || !twice || kandelo_continuation_enter(once) != 1 ||
        kandelo_continuation_enter(twice) != 1)
        return 1;
#ifdef FORKS
    pid_t child = fork();
    if (child == 0) {
        finish("child", once, twice);
        _exit(0);
    }
    int status;
    if (child < 0 || waitpid(child, &status, 0) != child || status != 0)
        return 1;
#endif
    finish("parent", once, twice);
    return 0;
}
