// A posix_spawn child whose Worker the host cannot start ends like a process
// the system killed, and the computer keeps running.
//
// The parent spawns this program twice from /bin/spawn-worker-start-refusal.
// The first child's environment carries
// KANDELO_TEST_SPAWN_WORKER_START_FAILURE=once, which makes the host's Worker
// construction for that child fail the way an engine refusing resources
// fails it. posix_spawn has already returned that child's pid, so the parent
// must receive SIGCHLD and reap it with a SIGKILL wait status. The second
// spawn, with no injection, must start and exit normally.
//
// WHY C: the test must drive posix_spawn, SIGCHLD and waitpid through libc
// the way guest C programs do, so the parent sees the wait status a real
// program would.
//
// Expected output on PASS:
//   REFUSED: signaled sig=9
//   SECOND: exited status=7
//   PASS: SPAWN_WORKER_START_REFUSAL

#include <errno.h>
#include <signal.h>
#include <spawn.h>
#include <stdio.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

#define SELF "/bin/spawn-worker-start-refusal"

static volatile sig_atomic_t sigchld_count;

static void on_sigchld(int signo) {
    (void)signo;
    sigchld_count++;
}

static int spawn_and_wait(char **envp, int *status) {
    char *argv[] = { (char *)"spawn-worker-start-refusal", (char *)"child", NULL };
    pid_t pid = -1;
    int rc = posix_spawn(&pid, SELF, NULL, NULL, argv, envp);
    if (rc != 0) {
        printf("FAIL: posix_spawn rc=%d (%s)\n", rc, strerror(rc));
        return -1;
    }
    pid_t waited;
    do {
        waited = waitpid(pid, status, 0);
    } while (waited < 0 && errno == EINTR);
    if (waited != pid) {
        printf("FAIL: waitpid(%d) returned %d errno=%d\n", pid, waited, errno);
        return -1;
    }
    return 0;
}

int main(int argc, char **argv) {
    if (argc > 1 && strcmp(argv[1], "child") == 0) {
        return 7;
    }

    struct sigaction action;
    memset(&action, 0, sizeof action);
    action.sa_handler = on_sigchld;
    action.sa_flags = SA_RESTART;
    sigemptyset(&action.sa_mask);
    if (sigaction(SIGCHLD, &action, NULL) != 0) {
        printf("FAIL: sigaction errno=%d\n", errno);
        return 1;
    }

    int status = 0;
    char *refused_env[] = { (char *)"KANDELO_TEST_SPAWN_WORKER_START_FAILURE=once", NULL };
    if (spawn_and_wait(refused_env, &status) != 0) return 1;
    if (!WIFSIGNALED(status)) {
        printf("FAIL: refused child status=0x%x was not a signal death\n", status);
        return 1;
    }
    printf("REFUSED: signaled sig=%d\n", WTERMSIG(status));
    if (WTERMSIG(status) != SIGKILL) {
        printf("FAIL: refused child died of signal %d, expected SIGKILL\n", WTERMSIG(status));
        return 1;
    }
    // The kernel sends SIGCHLD when it records the death, before any wait
    // can report it, so the handler has run by now.
    if (sigchld_count < 1) {
        printf("FAIL: no SIGCHLD for the refused child\n");
        return 1;
    }

    char *plain_env[] = { NULL };
    if (spawn_and_wait(plain_env, &status) != 0) return 1;
    if (!WIFEXITED(status)) {
        printf("FAIL: second child status=0x%x did not exit\n", status);
        return 1;
    }
    printf("SECOND: exited status=%d\n", WEXITSTATUS(status));
    if (WEXITSTATUS(status) != 7) {
        printf("FAIL: second child exit status %d, expected 7\n", WEXITSTATUS(status));
        return 1;
    }

    printf("PASS: SPAWN_WORKER_START_REFUSAL\n");
    fflush(stdout);
    return 0;
}
