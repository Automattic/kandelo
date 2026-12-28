/*
 * Forks in each way that needs the kernel's help in the program's own Worker:
 * from main, from a child, with vfork and from a thread. Used by
 * host/test/fork-without-multi-memory.test.ts. WHY C: the program must reach
 * fork and pthread_create the way a libc program does.
 *
 * With an argument it leaves out vfork, which memory groups do not have.
 */
#include <pthread.h>
#include <stdio.h>
#include <sys/wait.h>
#include <unistd.h>

typedef int (*function)(int);
static int add(int value) { return value + 1; }
static int twice(int value) { return value * 2; }
static function volatile functions[2] = { add, twice };
static __thread int own = 5;
static int global = 6;

static int ends_with(pid_t child, int wanted)
{
    int status;
    return child > 0 && waitpid(child, &status, 0) == child && WIFEXITED(status) && WEXITSTATUS(status) == wanted;
}

static void *in_thread(void *unused)
{
    (void)unused;
    own = 9;
    pid_t child = fork();
    if (child == 0) _exit(own + functions[1](global));
    return ends_with(child, 21) ? &global : NULL;
}

int main(int argc, char **argv)
{
    volatile int local = 30;
    (void)argv;
    global = 6;
    pid_t child = fork();
    if (child == 0) {
        child = fork();
        if (child == 0) _exit(local + functions[0](global));
        _exit(ends_with(child, 37) ? 1 : 2);
    }
    if (!ends_with(child, 1)) return puts("fork"), 1;

    if (argc == 1) {
        child = vfork();
        if (child == 0) _exit(12);
        if (!ends_with(child, 12)) return puts("vfork"), 1;
    }

    pthread_t thread;
    void *result;
    if (pthread_create(&thread, NULL, in_thread, NULL) != 0 || pthread_join(thread, &result) != 0 || result == NULL)
        return puts("thread"), 1;
    puts("ok");
    return 0;
}
