#include <pthread.h>
#include <sys/wait.h>
#include <unistd.h>

static void *run(void *value) { *(int *)value += 1; return 0; }

/* Needs what only the program can supply: fork() and new threads. */
int deep_value(void)
{
    int value = 39, status;
    pthread_t thread;
    if (pthread_create(&thread, 0, run, &value) || pthread_join(thread, 0))
        return -1;
    pid_t child = fork();
    if (child == 0)
        _exit(value + 1);
    return child > 0 && waitpid(child, &status, 0) == child ? WEXITSTATUS(status) : -2;
}
