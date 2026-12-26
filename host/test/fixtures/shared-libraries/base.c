#include "base.h"
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <semaphore.h>
#include <stdio.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

int base_counter = 5;
const char *const base_names[2] = {"base", "library"};
base_op base_ops[2] = {base_add, base_multiply};
static _Thread_local int thread_value = 7;
static char events[256];

void base_log(const char *event)
{
    if (events[0]) strcat(events, ",");
    strcat(events, event);
}
const char *base_events(void) { return events; }

static sem_t work, done;
static long (*early_callback)(void);
static long early_value;
static void *early_thread(void *unused)
{
    while (!sem_wait(&work)) {
        early_value = early_callback();
        sem_post(&done);
    }
    return unused;
}
long base_in_early_thread(long (*callback)(void))
{
    early_callback = callback;
    sem_post(&work);
    sem_wait(&done);
    return early_value;
}

static int early_result;
int base_early_result(void) { return early_result; }
static int opened_later;
int base_opened_later(void) { return opened_later; }

__attribute__((constructor)) static void base_construct(void)
{
    base_log("base");
    /* Every library is bound by now, so the program can use the later one. */
    early_result = program_early();
    /* libtop's constructor has not run. A library is ready when dlopen returns. */
    void *later = dlopen("libtop.so.1", RTLD_NOW);
    opened_later = later && strstr(events, "top") != 0;
    if (later) dlclose(later);
    pthread_t thread;
    sem_init(&work, 0, 0);
    sem_init(&done, 0, 0);
    if (!pthread_create(&thread, 0, early_thread, 0)) pthread_detach(thread);
    /* A child forked here still has libtop's constructor to run. */
    int status = 1;
    pid_t child = fork();
    if (!child) _exit(base_counter != 5);
    if (waitpid(child, &status, 0) != child || status) early_result = -1;
}
/* Clang registers a destructor in a constructor of the same priority. This one
 * must come before base_construct, which opens a library that is destroyed
 * first. */
__attribute__((destructor(101))) static void base_destroy(void) { puts("destroy base"); fflush(stdout); }

int base_add(int a, int b) { return a + b; }
int base_multiply(int a, int b) { return a * b; }
base_op base_add_address(void) { return base_add; }
int base_apply(int (*callback)(void *, int), void *context, int count)
{
    int total = 0;
    for (int i = 0; i < count; ++i) total += callback(context, i);
    return total;
}
int base_sum(const int *values, int count)
{
    int total = 0;
    while (count--) total += *values++;
    return total;
}
__attribute__((weak)) int base_replaceable(void) { return 1; }
__attribute__((noinline)) int base_ordinary(void) { return 1; }
__attribute__((weak)) int base_not_replaced(void) { return 1; }
int base_call_replaceable(void) { return base_replaceable(); }
int base_call_ordinary(void) { return base_ordinary(); }
int base_call_not_replaced(void) { return base_not_replaced(); }
void base_store(int *out, int value) { *out = value; }
int base_open_missing(void) { return open("/no/such/file", O_RDONLY); }
int *base_thread_value(void) { return &thread_value; }
int base_fork(void) { return fork(); }
int base_use_program(int value) { return program_hook(value) + program_value; }
int *base_program_value_address(void) { return &program_value; }
