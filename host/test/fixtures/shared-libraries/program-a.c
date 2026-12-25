/* Exercises libtop.so and libbase.so from a program linked against them. */
#include "top.h"
#include <dlfcn.h>
#include <errno.h>
#include <pthread.h>
#include <setjmp.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

int program_value = 1000;
int program_hook(int value) { return value * 2; }
int program_early(void) { return top_compute(0) + (&top_calls != 0); }

/* libbase defines these too. A program can replace a weak function. */
int base_replaceable(void) { return 2; }
#ifndef STATIC_LIBRARIES /* One static link cannot define this twice. */
int base_ordinary(void) { return 2; }
#endif

/* Library addresses in the program's own initialized data. Volatile, so that
 * the checks below read them instead of a value the compiler knows. */
static volatile base_op saved_op = base_multiply;
static int *volatile saved_counter = &base_counter;
static const char *const *volatile saved_name = &base_names[1];

/* A library address in thread-local data. */
static _Thread_local int *thread_counter = &base_counter;
/* An address in the program itself, which it also reads as a library would. */
static _Thread_local int *volatile thread_own = &program_value;

static int failures;
#define CHECK(condition) do { \
    if (!(condition)) { ++failures; printf("FAILED line %d: %s\n", __LINE__, #condition); } \
} while (0)

/* The earliest priority a program may use. */
__attribute__((constructor(101))) static void program_construct(void) { base_log("program"); }

static int add_to(void *context, int value) { *(int *)context += value; return value; }

static jmp_buf escape;
static int leave(void *context, int value) { if (value == 2) longjmp(escape, 5); return *(int *)context = value; }

static void *thread_main(void *argument)
{
    int *seen = argument;
    CHECK(*base_thread_value() == 7);
    *base_thread_value() = 70;
    CHECK(top_thread_sum() == 101 + 70);
    errno = 0;
    CHECK(base_open_missing() == -1 && errno == ENOENT);
    CHECK(base_counter == 6 && saved_op(3, 4) == 12);
    CHECK(thread_counter == &base_counter && thread_own == &program_value);
    thread_counter = 0;
    CHECK(base_add_address() == base_add && top_compute(1) == 20);
    *seen = 1;
    return 0;
}

static long early_view(void) { return (long)&top_calls; }

static void *thread_in_child(void *unused)
{
    puts("thread in child");
    return unused;
}

static int child_status(pid_t pid)
{
    int status = -1;
    CHECK(waitpid(pid, &status, 0) == pid);
    return WIFEXITED(status) ? WEXITSTATUS(status) : -WTERMSIG(status);
}

int main(int argc, char **argv)
{
    if (argc > 1 && !strcmp(argv[1], "events")) {
        printf("%s\n", base_events());
        return 0;
    }
    /* Calls and data, both ways. */
    CHECK(!strcmp(base_events(), "base,top,program"));
    CHECK(base_early_result() == 11 && base_opened_later() && top_calls == 1);
    CHECK(base_add(2, 3) == 5 && top_compute(4) == 50 && top_calls == 2);
    CHECK(base_in_early_thread(early_view) == (long)&top_calls);
    CHECK(base_counter == 5 && !strcmp(base_names[1], "library"));
    CHECK(base_use_program(21) == 1042);
    program_value = 2000;
    CHECK(base_use_program(21) == 2042 && base_program_value_address() == &program_value);
    CHECK(top_bump_base() == 6 && base_counter == 6 && *saved_counter == 6);

    /* The library calls the program's replacement of its weak function, and
     * its own ordinary function. */
    CHECK(base_replaceable() == 2 && base_call_replaceable() == 2);
#ifndef STATIC_LIBRARIES
    CHECK(base_ordinary() == 2);
#endif
    CHECK(base_call_ordinary() == 1);
    CHECK(base_not_replaced() == 1 && base_call_not_replaced() == 1);

    /* One address per function, wherever it is taken. */
    base_op local = base_add;
    CHECK(local == base_add_address() && local == top_base_add() && local == base_ops[0]);
    CHECK(saved_op == base_ops[1] && saved_op(6, 7) == 42);
    CHECK(saved_counter == &base_counter && !strcmp(*saved_name, "library"));

    /* Callbacks and the program's memory. */
    int total = 0, values[4] = {1, 2, 3, 4};
    CHECK(base_apply(add_to, &total, 5) == 10 && total == 10);
    CHECK(base_sum(values, 4) == 10);
    int *heap = malloc(sizeof(*heap));
    base_store(heap, 77);
    CHECK(*heap == 77);
    free(heap);

    /* A Wasm exception that starts in the program, passes a library frame
     * and is caught in the program. */
    volatile int last = -1;
    int jumped = setjmp(escape);
    if (jumped == 0) base_apply(leave, (void *)&last, 5);
    CHECK(jumped == 5 && last == 1);

    errno = 0;
    CHECK(base_open_missing() == -1 && errno == ENOENT);

    /* Threads: own thread-local data, shared library data. */
    *base_thread_value() = 8;
    int seen = 0;
    pthread_t thread;
    thread_own = 0;
    CHECK(pthread_create(&thread, 0, thread_main, &seen) == 0);
    CHECK(pthread_join(thread, 0) == 0 && seen == 1);
    CHECK(*base_thread_value() == 8 && top_thread_sum() == 101 + 8);
    CHECK(thread_counter == &base_counter && thread_own == 0);

    /* dlopen of a library that is already linked. */
    void *handle = dlopen("libtop.so.1", RTLD_NOW);
    CHECK(handle != 0);
    if (handle) {
        CHECK(dlsym(handle, "top_compute") == (void *)top_compute);
        CHECK(dlsym(handle, "base_counter") == &base_counter);
        CHECK(dlclose(handle) == 0 && top_compute(0) == 10);
    } else {
        printf("dlopen: %s\n", dlerror());
    }
    CHECK(dlsym(RTLD_DEFAULT, "base_add") == (void *)base_add);

    /* fork: a private copy of the library's writable data. */
    fflush(stdout);
    pid_t pid = fork();
    if (pid == 0) {
        CHECK(base_counter == 6 && *base_thread_value() == 8);
        base_counter = 60;
        CHECK(top_bump_base() == 61 && saved_op(2, 5) == 10 && local(1, 1) == 2);
        CHECK(base_use_program(1) == 2002 && base_add_address() == base_add);
        CHECK(pthread_create(&thread, 0, thread_in_child, 0) == 0);
        pthread_join(thread, 0);
        fflush(stdout);
        _exit(failures ? 1 : 0);
    }
    CHECK(pid > 0 && child_status(pid) == 0 && base_counter == 6);

    /* vfork: the child runs on this process's libraries. Memory groups have
     * no vfork (docs/shared-memory-groups.md). */
    pid = vfork();
    if (pid == 0) _exit(base_add(40, top_compute(0) == 10));
    CHECK(pid > 0 ? child_status(pid) == 41 : errno == EOPNOTSUPP);

    /* fork called by the library itself, then exec of the other program. */
    pid = base_fork();
    if (pid == 0) {
        execl("/bin/program-b", "program-b", "from-a", (char *)0);
        _exit(99);
    }
    CHECK(pid > 0 && child_status(pid) == 3 && base_counter == 6);

    printf("%s\n", failures ? "program-a failed" : "program-a passed");
    return failures != 0;
}
