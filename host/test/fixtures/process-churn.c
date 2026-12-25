/*
 * Starts many programs one after another, as a shell script does: each round
 * forks a child, the child execs a program that exits, and the parent reaps
 * it. At most two processes are alive at a time, so a host that gives an
 * ended process's memory back can run any number of rounds. WHY C: the
 * program must reach fork, exec and waitpid the way a libc program does.
 *
 * Usage: process-churn ROUNDS. Prints "launched N" when every round
 * succeeded; otherwise names the round and call that failed and exits 1.
 * Used by apps/browser-demos/test/bundled-process-churn.spec.ts, which runs
 * it as /bin/churn.
 */
#include <errno.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

int main(int argc, char **argv)
{
    if (argc != 2) return 2;
    if (strcmp(argv[1], "exit") == 0) return 0;

    int rounds = atoi(argv[1]);
    for (int round = 1; round <= rounds; round++) {
        pid_t child = fork();
        if (child < 0) {
            printf("round %d: fork: %s\n", round, strerror(errno));
            return 1;
        }
        if (child == 0) {
            execl("/bin/churn", "churn", "exit", (char *)NULL);
            _exit(errno);
        }
        int status;
        if (waitpid(child, &status, 0) != child || !WIFEXITED(status)) {
            printf("round %d: the child did not exit normally\n", round);
            return 1;
        }
        if (WEXITSTATUS(status) != 0) {
            printf("round %d: exec: %s\n", round, strerror(WEXITSTATUS(status)));
            return 1;
        }
    }
    printf("launched %d\n", rounds);
    return 0;
}
