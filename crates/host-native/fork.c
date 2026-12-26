/* Forks from a deep stack, from a child and from a thread, and vforks to exit
 * and to exec itself from its image, where the kernel finds it as /program. */
#include <errno.h>
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/shm.h>
#include <sys/wait.h>
#include <unistd.h>

static int written = 1;
static int *shared;

static int ended_with(pid_t pid)
{
    int status;
    return pid > 0 && waitpid(pid, &status, 0) == pid && WIFEXITED(status) ? WEXITSTATUS(status) : -1;
}

/* The caller's locals and its memory are the child's own. */
__attribute__((noinline)) static int fork_deep(int depth, int sum)
{
    int here[4] = { depth, sum, depth * sum, 7 };
    if (depth) {
        int below = fork_deep(depth - 1, sum + depth);
        return here[0] == depth && here[3] == 7 ? below : -1;
    }
    pid_t pid = fork();
    if (pid == 0) {
        written = 2;
        shared[0] = getppid();
        /* A child can have children too, and a call can fork twice. */
        for (int i = 0; i < 2; i++) {
            pid_t grandchild = fork();
            if (grandchild == 0)
                _exit(written == 2 && here[1] == sum ? 4 + i : 20);
            if (ended_with(grandchild) != 4 + i)
                _exit(21);
        }
        return 100 + sum;
    }
    return ended_with(pid);
}

static void *fork_in_thread(void *argument)
{
    pid_t pid = fork();
    if (pid == 0)
        _exit(*(int *)argument + 1);
    *(int *)argument = ended_with(pid);
    return 0;
}

static int fail(const char *what)
{
    fprintf(stderr, "%s: %s\n", what, strerror(errno));
    return 1;
}

int main(int argc, char **argv)
{
    if (argc == 2)
        return written == 1 && !strcmp(argv[1], "executed") ? 9 : 22;

    pid_t self = getpid();
    int id = shmget(IPC_PRIVATE, sizeof(int), IPC_CREAT | 0600);
    if ((shared = shmat(id, 0, 0)) == (void *)-1)
        return fail("shmat");

    int result = fork_deep(5, 0);
    if (getpid() != self)
        return result == 115 && getppid() == self ? 6 : 23;
    if (result != 6 || written != 1 || shared[0] != self)
        return fail("a fork from a deep stack");

    pthread_t thread;
    int value = 11;
    if (pthread_create(&thread, 0, fork_in_thread, &value) || pthread_join(thread, 0) || value != 12)
        return fail("a fork from a thread");

    /* A vfork child writes to its parent's memory, and the parent waits. */
    volatile int seen = 0;
    pid_t pid = vfork();
    if (pid == 0) {
        written = 3;
        seen = getppid();
        _exit(8);
    }
    if (ended_with(pid) != 8 || written != 3 || seen != self)
        return fail("a vfork child that exits");
    char *arguments[] = { "program", "executed", 0 };
    pid = vfork();
    if (pid == 0) {
        execv("/missing", arguments);
        written = errno;
        execv("/program", arguments);
        _exit(24);
    }
    if (written != ENOENT || ended_with(pid) != 9)
        return fail("a vfork child that execs");
    if (waitpid(-1, 0, 0) != -1 || errno != ECHILD)
        return fail("a child is left");
    puts("FORK_PASS");
    return 0;
}
