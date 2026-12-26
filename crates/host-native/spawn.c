/* Spawns itself from its image, where the kernel finds it as /program. */
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <spawn.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

#define CHILDREN 3

static int kept = 1;

static int child(const char *role)
{
    const char *environment = getenv("SPAWN_TEST");
    char line[16];
    /* A new program in a memory of its own, with the descriptors it was given. */
    if (++kept != 2 || !environment || strcmp(environment, "from the parent"))
        return 20;
    if (read(0, line, sizeof line) != 6 || memcmp(line, "input\n", 6) || fcntl(9, F_GETFD) != -1)
        return 21;
    if (!strcmp(role, "killed"))
        raise(SIGTERM);
    if (!strcmp(role, "nested")) {
        char *argv[] = { "program", "leaf", 0 }, *envp[] = { 0 };
        pid_t pid;
        int status;
        if (posix_spawn(&pid, "/program", 0, 0, argv, envp) || waitpid(pid, &status, 0) != pid)
            return 22;
        return WIFEXITED(status) ? WEXITSTATUS(status) : 23;
    }
    return printf("child %d\n", (int)getppid()) > 0 ? 5 : 24;
}

static int fail(const char *what, int error)
{
    fprintf(stderr, "%s: %s\n", what, strerror(error));
    return 1;
}

int main(int argc, char **argv)
{
    static const char *const roles[CHILDREN] = { "writes", "killed", "nested" };
    char *envp[] = { "SPAWN_TEST=from the parent", 0 };
    pid_t pids[CHILDREN], pid;
    int error, status, output[2];

    if (argc == 2)
        return strcmp(argv[1], "leaf") ? child(argv[1]) : 6;
    kept = 100;

    char *missing[] = { "missing", 0 };
    if ((error = posix_spawn(&pid, "/missing", 0, 0, missing, envp)) != ENOENT)
        return fail("a missing program", error);
    if ((error = posix_spawn(&pid, "/probe", 0, 0, missing, envp)) != EACCES)
        return fail("a file that is no program", error);
    if (waitpid(-1, &status, 0) != -1 || errno != ECHILD)
        return fail("a failed spawn left a child", errno);

    if (pipe(output) || fcntl(output[0], F_DUPFD_CLOEXEC, 9) != 9)
        return fail("pipe", errno);
    for (int i = 0; i < CHILDREN; i++) {
        char *arguments[] = { "program", (char *)roles[i], 0 };
        posix_spawn_file_actions_t actions;
        int input[2];
        if (pipe(input) || write(input[1], "input\n", 6) != 6)
            return fail("pipe", errno);
        posix_spawn_file_actions_init(&actions);
        posix_spawn_file_actions_adddup2(&actions, input[0], 0);
        posix_spawn_file_actions_adddup2(&actions, output[1], 1);
        if ((error = posix_spawn(&pids[i], "/program", &actions, 0, arguments, envp)))
            return fail("posix_spawn", error);
        posix_spawn_file_actions_destroy(&actions);
        close(input[0]);
        close(input[1]);
    }
    close(output[1]);

    char expected[32], line[32];
    int length = snprintf(expected, sizeof expected, "child %d\n", (int)getpid());
    if (read(output[0], line, sizeof line) != length || memcmp(line, expected, length))
        return fail("the child's output", errno);
    static const int results[CHILDREN] = { 5 << 8, SIGTERM, 6 << 8 };
    for (int i = CHILDREN; i-- > 0;)
        if (waitpid(pids[i], &status, 0) != pids[i] || status != results[i]) {
            fprintf(stderr, "child %s ended with %#x\n", roles[i], status);
            return 1;
        }
    if (kept != 100)
        return fail("the parent's memory", 0);
    puts("spawned");
    return 0;
}
