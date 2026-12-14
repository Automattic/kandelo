/*
 * exec-after-thread-exit.c — exec right after a pthread exits.
 *
 * Each round forks a child that creates a thread, joins it, and execs
 * /bin/exec-child at once, as a Ruby child of IO.popen does after its helper
 * thread finishes. pthread_join returns when the kernel completes the
 * thread's exit, so the exec commits while the thread's host Worker is still
 * stopping. Prints the slowest round so the test can check that exec does not
 * wait for that Worker longer than it takes to stop.
 */
#include <pthread.h>
#include <stdio.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

enum { ROUNDS = 6 };

static void *finish(void *arg) {
    return arg;
}

static double now_ms(void) {
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return (double)ts.tv_sec * 1e3 + (double)ts.tv_nsec / 1e6;
}

int main(void) {
    double slowest = 0;
    for (int round = 0; round < ROUNDS; ++round) {
        double start = now_ms();
        pid_t pid = fork();
        if (pid < 0) {
            perror("fork");
            return 1;
        }
        if (pid == 0) {
            pthread_t thread;
            if (pthread_create(&thread, NULL, finish, NULL) != 0) _exit(2);
            if (pthread_join(thread, NULL) != 0) _exit(3);
            char *argv[] = { "exec-child", NULL };
            char *envp[] = { NULL };
            execve("/bin/exec-child", argv, envp);
            _exit(4);
        }
        int status = 0;
        if (waitpid(pid, &status, 0) != pid) {
            perror("waitpid");
            return 5;
        }
        if (!WIFEXITED(status) || WEXITSTATUS(status) != 42) {
            fprintf(stderr, "round %d: child status 0x%x\n", round, status);
            return 6;
        }
        double elapsed = now_ms() - start;
        if (elapsed > slowest) slowest = elapsed;
    }
    printf("exec-after-thread-exit rounds=%d slowest_ms=%.0f\n", ROUNDS, slowest);
    return 0;
}
