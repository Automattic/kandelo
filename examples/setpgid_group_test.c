/* setpgid joins only an existing process group in the caller's session.
 *
 * POSIX setpgid(): EPERM when "the value of the pgid argument is valid but
 * does not match the process ID of the process indicated by the pid argument
 * and there is no process with a process group ID that matches the value of
 * the pgid argument in the same session as the calling process." Ruby's
 * test_execopts_pgroup spawns with pgroup: <a non-leader's pid> and expects
 * that EPERM. */
#include <errno.h>
#include <signal.h>
#include <stdio.h>
#include <sys/wait.h>
#include <unistd.h>

static int fail(const char *what, int value)
{
    fprintf(stderr, "FAIL %s: %d\n", what, value);
    return 1;
}

/* A child that stays in the parent's group until told to lead its own group,
 * then waits to be killed. */
static pid_t spawn_sibling(int command[2], int ready[2])
{
    if (pipe(command) != 0 || pipe(ready) != 0)
        return -1;
    pid_t pid = fork();
    if (pid != 0)
        return pid;
    char byte;
    if (read(command[0], &byte, 1) != 1)
        _exit(2);
    if (setpgid(0, 0) != 0)
        _exit(3);
    if (write(ready[1], "r", 1) != 1)
        _exit(4);
    for (;;)
        pause();
}

int main(void)
{
    int command[2], ready[2];
    pid_t sibling = spawn_sibling(command, ready);
    if (sibling < 0)
        return fail("fork sibling", errno);

    /* The sibling's pid names no group yet: joining it is EPERM, from the
     * process itself and from its parent. */
    pid_t joiner = fork();
    if (joiner < 0)
        return fail("fork joiner", errno);
    if (joiner == 0) {
        errno = 0;
        if (setpgid(0, sibling) != -1 || errno != EPERM)
            _exit(10);
        if (getpgrp() != getpgid(getppid()))
            _exit(11);
        /* Joining the parent's existing group is allowed. */
        if (setpgid(0, getpgid(getppid())) != 0)
            _exit(12);
        _exit(0);
    }
    int status = 0;
    if (waitpid(joiner, &status, 0) != joiner || !WIFEXITED(status) ||
        WEXITSTATUS(status) != 0)
        return fail("self setpgid to a missing group", status);

    pid_t child = fork();
    if (child < 0)
        return fail("fork child", errno);
    if (child == 0) {
        pause();
        _exit(0);
    }
    errno = 0;
    if (setpgid(child, sibling) != -1 || errno != EPERM)
        return fail("parent setpgid of a child to a missing group", errno);

    /* Once the sibling leads its own group, both joins succeed. */
    char byte;
    if (write(command[1], "g", 1) != 1 || read(ready[0], &byte, 1) != 1)
        return fail("sibling setpgid(0, 0)", errno);
    if (setpgid(child, sibling) != 0)
        return fail("parent setpgid of a child to an existing group", errno);
    if (getpgid(child) != sibling)
        return fail("child's group after joining", getpgid(child));

    kill(child, SIGKILL);
    kill(sibling, SIGKILL);
    waitpid(child, NULL, 0);
    waitpid(sibling, NULL, 0);
    puts("PASS setpgid group");
    return 0;
}
