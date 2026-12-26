// A pthread forks, and the child returns from the thread's start routine
// instead of calling _exit. The child's only thread is the one that forked
// (POSIX fork), so its return ends the child with status 0, as returning
// from the last thread's start routine does. The parent's thread resumes
// with the child's pid, after a few frames of its own, and joins normally.
#include <pthread.h>
#include <stdio.h>
#include <sys/wait.h>
#include <unistd.h>

static pid_t child_pid = -1;

static int __attribute__((noinline)) fork_below(int depth, int *saved) {
    int local = depth * 7;
    if (depth > 0) return fork_below(depth - 1, saved) + local;
    pid_t pid = fork();
    *saved = local + 42;
    return pid;
}

static void *forking_thread(void *arg) {
    int saved = 0;
    int sum = fork_below(3, &saved);
    // fork_below returns pid + 7 * (1 + 2 + 3).
    pid_t pid = sum - 42;
    if (pid < 0) {
        printf("FAIL: fork\n");
        fflush(stdout);
        return arg;
    }
    if (pid == 0) {
        printf("CHILD_THREAD: saved=%d\n", saved);
        fflush(stdout);
        return NULL;
    }
    child_pid = pid;
    printf("PARENT_THREAD: saved=%d\n", saved);
    fflush(stdout);
    return NULL;
}

int main(void) {
    pthread_t thread;
    if (pthread_create(&thread, NULL, forking_thread, NULL) != 0) {
        printf("FAIL: pthread_create\n");
        return 1;
    }
    void *result = &result;
    pthread_join(thread, &result);
    if (result != NULL || child_pid < 0) {
        printf("FAIL: thread result\n");
        return 1;
    }
    int status = -1;
    if (waitpid(child_pid, &status, 0) != child_pid) {
        printf("FAIL: waitpid\n");
        return 1;
    }
    if (!WIFEXITED(status) || WEXITSTATUS(status) != 0) {
        printf("FAIL: child status=%d\n", status);
        return 1;
    }
    printf("PASS\n");
    return 0;
}
