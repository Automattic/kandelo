/* A program that uses guest-local continuations and can dlopen, but cannot
 * fork. A continuation on the main thread, and one on a pthread that started
 * before the library was loaded, each call the library on both sides of a
 * suspend. The pthread's table does not hold the library's functions until
 * wasm-fork-instrument's table barriers reconcile it, so a continuation must
 * not cost the program those barriers.
 *
 * With a second argument, the continuation of that name ("main" or "thread")
 * instead suspends in a callback the library makes, so a function of the
 * library is on the stack being suspended. */
#include "continuation.h"

#include <dlfcn.h>
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

enum { STACK_SIZE = 64 * 1024 };

typedef int (*value_fn)(int);
static value_fn volatile value;
static int (*volatile call)(value_fn, int);
static const char *through = "";
static pthread_barrier_t started, loaded;

static int suspend(int x)
{
    kandelo_continuation_suspend();
    return x;
}

static void body_through(void *argument)
{
    *(int *)argument = call(suspend, 21);
}

static void body(void *argument)
{
    int *total = argument;
    *total += value(20);
    kandelo_continuation_suspend();
    *total += value(*total);
}

static int run(const char *who)
{
    int total = 0;
    char *stack = malloc(STACK_SIZE);
    if (!stack) return 1;
    struct kandelo_continuation *continuation =
        kandelo_continuation_create(stack, stack + STACK_SIZE,
            strcmp(who, through) ? body : body_through, &total);
    if (!continuation || kandelo_continuation_enter(continuation) != 1) return 1;
    int suspended = total;
    if (kandelo_continuation_enter(continuation) != 0) return 1;
    printf("%s %d %d\n", who, suspended, total);
    return kandelo_continuation_destroy(continuation);
}

static void *thread_main(void *unused)
{
    (void)unused;
    pthread_barrier_wait(&started);
    pthread_barrier_wait(&loaded);
    return (void *)(long)run("thread");
}

int main(int argc, char **argv)
{
    pthread_t thread;
    void *failed;
    if (argc < 2 || argc > 3 || pthread_barrier_init(&started, 0, 2)
        || pthread_barrier_init(&loaded, 0, 2)
        || pthread_create(&thread, 0, thread_main, 0))
        return 2;
    if (argc == 3) through = argv[2];
    pthread_barrier_wait(&started);
    void *library = dlopen(argv[1], RTLD_NOW);
    if (!library) {
        printf("%s\n", dlerror());
        return 3;
    }
    value = (value_fn)dlsym(library, "plugin_value");
    call = (int (*)(value_fn, int))dlsym(library, "plugin_call");
    if (!value || !call || run("main")) return 4;
    fflush(stdout);
    pthread_barrier_wait(&loaded);
    if (pthread_join(thread, &failed) || failed) return 5;
    return dlclose(library);
}
