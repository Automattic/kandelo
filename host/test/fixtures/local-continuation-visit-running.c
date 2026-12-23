/* A collector must find what a running continuation's callers hold while they
 * are still saved: only the function that suspended comes back on a resume.
 * `holds` keeps an object's address in a wasm local, which no shadow stack
 * scan finds, so while `holds` is saved only the saved record has it. */
#include "continuation.h"

#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define NOINLINE __attribute__((noinline))

static struct kandelo_continuation *continuation;
static uintptr_t hidden;
static int found[4], visits;

static void visit(void *address, size_t size, void *argument)
{
    int *count = argument;
    for (size_t at = 0; at + sizeof(uintptr_t) <= size; at += sizeof(uintptr_t)) {
        uintptr_t word;
        memcpy(&word, (char *)address + at, sizeof word);
        *count += word == ~hidden;
    }
}

NOINLINE static void look(void)
{
    kandelo_continuation_visit_saved(continuation, visit, &found[visits++]);
}

NOINLINE static void suspends(void)
{
    look(); /* running for the first time: nothing is saved */
    kandelo_continuation_suspend();
    look(); /* resumed, with `holds` still saved */
}

NOINLINE static int *make(void)
{
    int *object = malloc(sizeof *object);
    *object = 42;
    hidden = ~(uintptr_t)object;
    return object;
}

NOINLINE static int holds(void)
{
    int *object = make();
    suspends();
    look(); /* back in `holds`; its caller, still saved, never had the address */
    return *object;
}

static void body(void *result)
{
    *(int *)result = holds();
}

int main(void)
{
    enum { STACK_SIZE = 64 * 1024 };
    char *stack = malloc(STACK_SIZE);
    int result = 0;
    continuation = kandelo_continuation_create(stack, stack + STACK_SIZE, body, &result);
    if (!stack || !continuation || kandelo_continuation_enter(continuation) != 1)
        return 1;
    int suspended = 0;
    kandelo_continuation_visit_saved(continuation, visit, &suspended);
    if (kandelo_continuation_enter(continuation) != 0)
        return 2;
    printf("suspended %d, running %d %d %d, result %d\n", suspended > 0,
        found[0] > 0, found[1] > 0, found[2] > 0, result);
    return kandelo_continuation_destroy(continuation);
}
