/* A program that uses a library's thread-local variables. It must print the
 * same as when the library is linked statically. */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <pthread.h>
#include <stdio.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>
#include "local.h"

long local_user(void);
int local_user_agrees(void);
int local_user_program(void);
__thread int program_local = 60;

/* Not inlined, so each use computes the address. */
__attribute__((noinline)) static long read_value(int i) { return local_state.values[i]; }

static int pointers_work(void)
{
    return local_pointers.own() + *local_pointers.hidden + *local_pointers.visible == 342 &&
           local_pointers.shared() == local_precision && local_pointers.shared == local_get &&
           local_pointers.visible == &local_constant;
}

static int found_by_name(void)
{
#ifdef STATIC_LIBRARIES
    return 1;
#else
    return dlsym(RTLD_DEFAULT, "local_precision") == &local_precision &&
           dlsym(RTLD_DEFAULT, "program_local") == &program_local;
#endif
}

static void show(const char *where)
{
    printf("%s: %ld %ld %s %ld %ld user=%ld one=%d %d %d pointers=%d\n", where, local_precision, local_get(),
           local_state.name, read_value(0), read_value(3), local_user(),
           &local_precision == local_address(), local_user_agrees(), found_by_name(), pointers_work());
}

static pthread_barrier_t barrier;
static void *in_thread(void *argument)
{
    long number = (long)argument;
    char name[16];
    /* Both threads hold their own values at once. */
    pthread_barrier_wait(&barrier);
    int fresh = local_precision == 5 && !strcmp(local_state.name, "initial") && local_user_program() == 60;
    local_precision = number;
    local_state.values[3] = number * 2;
    program_local = 60 + number;
    pthread_barrier_wait(&barrier);
    snprintf(name, sizeof(name), "thread %ld", number);
    strcpy(local_state.name, name);
    return (void *)(long)(fresh && local_get() == number && read_value(3) == number * 2 &&
                          local_user() == 1000 + number * 10 + 3 &&
                          local_user_program() == 60 + number && local_user_agrees() &&
                          found_by_name() && pointers_work() && !strcmp(local_state.name, name));
}

/* A child whose only thread is one that had not used the variables yet. */
static void *forks(void *argument)
{
    pid_t child = fork();
    if (!child) {
        local_precision += 2;
        _exit(local_get() == 7 && local_user() == 1073 && local_user_agrees() ? 9 : 1);
    }
    int status;
    waitpid(child, &status, 0);
    return (void *)(long)WEXITSTATUS(status);
}

int main(void)
{
    show("start");
    local_precision = 7;
    local_state.values[0] = 11;
    show("written here");
    local_set(8);
    program_local = 61;
    show("written there");
    printf("of the program: %d %d\n", program_local, local_user_program());

    pthread_t threads[2];
    void *results[2];
    pthread_barrier_init(&barrier, 0, 2);
    for (long i = 0; i < 2; ++i) pthread_create(&threads[i], 0, in_thread, (void *)(100 + i));
    for (int i = 0; i < 2; ++i) pthread_join(threads[i], &results[i]);
    printf("threads: %ld %ld\n", (long)results[0], (long)results[1]);
    show("after threads");
    fflush(stdout);

    pid_t child = fork();
    if (!child) _exit(++local_precision == 9 && local_get() == 9 && read_value(0) == 11 ? 9 : 1);
    int status;
    waitpid(child, &status, 0);
    pthread_create(&threads[0], 0, forks, 0);
    pthread_join(threads[0], &results[0]);
    printf("fork: %d %ld %ld\n", WEXITSTATUS(status), (long)results[0], local_precision);
    return 0;
}
