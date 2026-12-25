/*
 * A parent that waits for a child which the test ends from outside. The child
 * is asleep in a system call ("sleep") or never makes one ("loop"). WHY C: the
 * program must reach fork and waitpid the way a libc program does.
 *
 * Prints "child PID", then "signal N" or "exit N" or "errno N".
 */
#include <errno.h>
#include <stdio.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

int main(int argc, char **argv)
{
    if (argc != 2) return 2;
    pid_t child = fork();
    if (child < 0) return 3;
    if (child == 0) {
        if (strcmp(argv[1], "loop") == 0)
            for (volatile unsigned turn = 0;; turn++) {}
        for (;;) pause();
    }
    printf("child %d\n", (int)child);
    fflush(stdout);
    int status;
    if (waitpid(child, &status, 0) != child) printf("errno %d\n", errno);
    else if (WIFSIGNALED(status)) printf("signal %d\n", WTERMSIG(status));
    else printf("exit %d\n", WEXITSTATUS(status));
    return 0;
}
