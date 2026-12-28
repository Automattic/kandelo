/* Forks while a library with fork handlers is loaded, then again after
 * unloading it. With the argument "race", forks while another thread loads and
 * unloads that library, whose constructor registers its handlers. With "far",
 * forks after another thread did so often enough that the library's functions
 * are past slot 1024 of the process's function table. */
#include <dlfcn.h>
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

static void prepare(void) { puts("program: before fork"); fflush(stdout); }

static void fork_once(void)
{
    int status;
    pid_t child = fork();
    if (!child) _exit(0);
    if (child < 0 || waitpid(child, &status, 0) != child || status) exit((puts("fork failed"), 1));
}

static void *load(void)
{
    void *library = dlopen("libforking.so.1", RTLD_NOW);
    if (!library) exit((puts(dlerror()), 1));
    return library;
}

static _Atomic int forking = 1;
static void *reload(void *unused)
{
    while (forking) dlclose(load());
    return 0;
}

static void *reload_far(void *unused)
{
    for (int i = 0; i < 600; ++i) dlclose(load());
    return 0;
}

int main(int argc, char **argv)
{
    if (argc > 1 && !strcmp(argv[1], "far")) {
        pthread_t thread;
        setenv("FORKING_QUIET", "1", 1);
        if (pthread_create(&thread, 0, reload_far, 0)) return 1;
        pthread_join(thread, 0);
        dlclose(load());
        fork_once();
        puts("done");
        return 0;
    }
    if (argc > 1) {
        pthread_t thread;
        setenv("FORKING_QUIET", "1", 1);
        if (pthread_create(&thread, 0, reload, 0)) return 1;
        for (int i = 0; i < 20; ++i) fork_once();
        forking = 0;
        pthread_join(thread, 0);
        puts("done");
        return 0;
    }
    pthread_atfork(prepare, 0, 0);
    void *library = load();
    fork_once();
    dlclose(library);
    puts("unloaded");
    fflush(stdout);
    fork_once();
    return 0;
}
