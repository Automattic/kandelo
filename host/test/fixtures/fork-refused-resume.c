/*
 * A fork the kernel refuses after the caller's frames were saved. Each
 * child is held alive, so the computer's process-memory budget fills; the
 * fork that does not fit returns -1 with ENOMEM or EAGAIN. The parent must
 * resume with its locals intact, and once the children have exited a later
 * fork must succeed. 64 MiB of ballast makes each copy large, so a small
 * budget fills after a few children whatever the exact charge per fork.
 */
#include <errno.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

#define BALLAST (64u << 20)
#define MAX_HELD 16

static int gate[2];
/* Volatile, so the compiler cannot elide the allocation it points to. */
static char *volatile ballast;

/* Fork from a few frames down, so the refusal resumes saved frames. */
static pid_t fork_held(int n, int *err) {
    if (n > 0) {
        int local = n * 10;
        pid_t pid = fork_held(n - 1, err);
        if (local != n * 10) return -2;
        return pid;
    }
    pid_t pid = fork();
    if (pid == 0) {
        char byte;
        close(gate[1]);
        (void)read(gate[0], &byte, 1);
        _exit(0);
    }
    if (pid < 0) *err = errno;
    return pid;
}

int main(void) {
    ballast = malloc(BALLAST);
    if (ballast == NULL) { printf("FAIL: ballast\n"); return 1; }
    memset(ballast, 1, BALLAST);
    if (pipe(gate) != 0) { perror("pipe"); return 1; }

    pid_t held[MAX_HELD];
    int count = 0, err = 0, saved = 41;
    for (;;) {
        if (count == MAX_HELD) {
            printf("FAIL: no fork was refused (memory %lu pages)\n",
                   (unsigned long)__builtin_wasm_memory_size(0));
            return 1;
        }
        pid_t pid = fork_held(3, &err);
        if (pid == -2) { printf("FAIL: a saved local changed\n"); return 1; }
        if (pid < 0) break;
        held[count++] = pid;
    }
    if (count == 0) { printf("FAIL: the first fork was refused\n"); return 1; }
    if (err != EAGAIN && err != ENOMEM) { printf("FAIL: refused errno=%d\n", err); return 1; }
    printf("REFUSED: %s after %d saved=%d\n", err == EAGAIN ? "EAGAIN" : "ENOMEM", count, saved + 1);

    close(gate[0]);
    close(gate[1]);
    for (int i = 0; i < count; i++) {
        int status = 0;
        if (waitpid(held[i], &status, 0) != held[i] || !WIFEXITED(status)) {
            printf("FAIL: held child wait\n");
            return 1;
        }
    }
    /* wait() returns before the host has released the child's memory: it
     * waits for the child's Worker to stop. Until then a fork may still be
     * refused, so keep trying for a while. */
    pid_t again;
    for (int tries = 0; (again = fork()) < 0 && errno == err && tries < 500; tries++) usleep(10000);
    if (again == 0) _exit(7);
    if (again < 0) { printf("FAIL: recovery fork errno=%d\n", errno); return 1; }
    int status = 0;
    if (waitpid(again, &status, 0) != again || WEXITSTATUS(status) != 7) {
        printf("FAIL: recovery child status=%d\n", status);
        return 1;
    }
    printf("RECOVERED ballast=%d\nPASS\n", ballast[BALLAST - 1]);
    free(ballast);
    return 0;
}
