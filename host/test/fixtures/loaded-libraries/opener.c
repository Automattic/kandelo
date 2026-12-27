/* Loads libuser.so and uses it from the program, a thread and a fork child.
 * `opener early` starts the thread before it loads the library.
 * `opener <count>` instead runs itself <count> times, one after another. */
#include <dlfcn.h>
#include <pthread.h>
#include <spawn.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

extern char **environ;
static int (*step)(void), (*calls)(void);

/* Two calls take the counter from n to n + 2 and add up to n + 1. */
static void *check(void *start)
{
    int first = step(), second = step();
    return (void *)(long)(first == (long)start + 1 && second == (long)start + 3 && calls() == 4);
}

static pthread_barrier_t loaded;

static void *check_when_loaded(void *start)
{
    pthread_barrier_wait(&loaded);
    return check(start);
}

static int run_copies(const char *self, int count)
{
    while (count--) {
        pid_t pid;
        int status;
        char *argv[] = {(char *)self, 0};
        if (posix_spawn(&pid, self, 0, 0, argv, environ) || waitpid(pid, &status, 0) != pid || status)
            return 1;
    }
    puts("copies passed");
    return 0;
}

int main(int argc, char **argv)
{
    int early = argc > 1 && !strcmp(argv[1], "early");
    if (argc > 1 && !early) return run_copies("/bin/opener", atoi(argv[1]));
    pthread_t thread;
    if (early && (pthread_barrier_init(&loaded, 0, 2) || pthread_create(&thread, 0, check_when_loaded, (void *)9L)))
        return 1;
    void *library = dlopen("libuser.so", RTLD_NOW);
    if (!library) {
        printf("dlopen: %s\n", dlerror());
        return 1;
    }
    step = (int (*)(void))dlsym(library, "user_step");
    calls = (int (*)(void))dlsym(library, "user_calls");
    int program = check((void *)5L) != 0;

    void *in_thread = 0;
    if (early) pthread_barrier_wait(&loaded);
    else if (pthread_create(&thread, 0, check, (void *)9L)) return 1;
    if (pthread_join(thread, &in_thread)) return 1;

    int status = 1;
    pid_t child = fork();
    /* The child has its own copy of the counter and of this thread's calls. */
    if (!child) _exit(step() != 14 || calls() != 6);
    if (waitpid(child, &status, 0) != child) return 1;
    int parent = step() == 14;
    printf("program=%d thread=%d child=%d parent=%d\n", program, in_thread != 0, status == 0, parent);
    return !(program && in_thread && !status && parent);
}
