/* Starts one child or thread in the way argv[1] names, once a line comes in,
 * and says how it ended. "exec" replaces this program. WHY C: the calls are those of a C program. */
#include <errno.h>
#include <pthread.h>
#include <spawn.h>
#include <stdio.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

extern char **environ;

static void *thread(void *argument) { return argument; }

int main(int argc, char **argv)
{
    char *again[] = { argv[0], "child", 0 };
    const char *how = argc > 1 ? argv[1] : "";
    pid_t child = -1;
    int status, error = 0;
    if (!strcmp(how, "child"))
        return 7;
    puts("ready");
    fflush(stdout);
    getchar();
    if (!strcmp(how, "thread")) {
        pthread_t id;
        error = pthread_create(&id, 0, thread, 0);
        if (!error)
            error = pthread_join(id, 0);
        puts(error ? strerror(error) : "joined");
        return 0;
    }
    if (!strcmp(how, "exec"))
        return execv(argv[0], again);
    if (!strcmp(how, "spawn"))
        error = posix_spawn(&child, argv[0], 0, 0, again, environ);
    else if ((child = !strcmp(how, "vfork") ? vfork() : fork()) == 0)
        _exit(7);
    if (child < 0) {
        puts(strerror(error ? error : errno));
        return 0;
    }
    if (waitpid(child, &status, 0) != child)
        return 1;
    if (WIFSIGNALED(status))
        printf("signal %d\n", WTERMSIG(status));
    else
        printf("exit %d\n", WEXITSTATUS(status));
    return 0;
}
