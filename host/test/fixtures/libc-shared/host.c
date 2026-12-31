/* A program that contains little of libc: it writes with write() only. It
 * loads the library argv[1] and calls its run(). */
#include <dlfcn.h>
#include <errno.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#ifdef FORKS
#include <sys/wait.h>
#endif
#ifdef THREADS
#include <pthread.h>
static void *nothing(void *argument) { return argument; }
#endif

#ifdef OPENER
void *open_library(const char *path);
#define dlopen(path, mode) open_library(path)
#endif

static int say(const char *text)
{
    write(2, text, strlen(text));
    write(2, "\n", 1);
    return 1;
}

int main(int argc, char **argv)
{
#ifdef THREADS
    pthread_t thread;
    if (pthread_create(&thread, 0, nothing, 0) || pthread_join(thread, 0)) return say("no threads");
#endif
#ifdef FORKS
    pid_t child = fork();
    if (!child) _exit(0);
    if (child < 0 || waitpid(child, 0, 0) != child) return say("no fork");
#endif
    /* Returns a variable of its own, with the numbers from before. */
    const unsigned short *before = seed48((unsigned short[]){1, 2, 3});
    void *library = dlopen(argv[1], RTLD_NOW);
    if (!library) return say(dlerror());
    int (*run)(void) = (int (*)(void))dlsym(library, "run");
    if (!run) return say(dlerror());
    if (run() != 42) return say("wrong result");
    /* The library changed libc's state through libc.so. */
    if (errno != ENOENT) return say("errno is not shared");
    const char *value = getenv("SET_BY_LIBRARY");
    if (!value || strcmp(value, "yes")) return say("the environment is not shared");
    /* The library calls srand48(), which only libc.so has. That must call this
     * program's seed48(), and not the one beside it. */
    if (before[0] != 1 || before[1] != 2 || before[2] != 3) return say("libc.so uses its own seed48()");
    /* A function that neither the program nor the library refers to. */
    long (*distance)(long) = (long (*)(long))dlsym(RTLD_DEFAULT, "labs");
    if (!distance || distance(-5) != 5) return say("dlsym does not find libc's labs()");
    if (dlsym(RTLD_DEFAULT, "no_such_function")) return say("found a function that does not exist");
    say(dlerror());
    return 0;
}
