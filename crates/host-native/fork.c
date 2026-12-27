/* Forks from a deep stack, from a child and from a thread, and vforks to exit
 * and to exec itself from its image, where the kernel finds it as /program.
 * Also stops a child and lets it go on, ends one with a signal, and forks
 * without the memory to save its stack. */
#include <errno.h>
#include <pthread.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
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
    /* Volatile, or the compiler makes this a loop without a stack. */
    volatile int here[4] = { depth, sum, depth * sum, 7 };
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
    return pid < 0 ? -2 : ended_with(pid);
}

static void *fork_in_thread(void *argument)
{
    pid_t pid = fork();
    if (pid == 0)
        _exit(*(int *)argument + 1);
    *(int *)argument = ended_with(pid);
    return 0;
}

static void nothing(int signal)
{
    (void)signal;
}

/* Whether SIGCHLD came for `pid` because of `code`. */
static int told(pid_t pid, int code)
{
    siginfo_t info;
    sigset_t child;
    sigemptyset(&child);
    sigaddset(&child, SIGCHLD);
    return sigtimedwait(&child, &info, &(struct timespec){0}) == SIGCHLD && info.si_pid == pid && info.si_code == code;
}

/* A stopped child waits, also with what it was given meanwhile. */
static int stopped_child(void)
{
    int status, signal;
    sigset_t given;
    sigemptyset(&given);
    sigaddset(&given, SIGUSR1);
    sigaddset(&given, SIGCHLD);
    shared[0] = 0;
    /* Without a handler, SIGCHLD is thrown away even while it is blocked. */
    if (sigaction(SIGCHLD, &(struct sigaction){.sa_handler = nothing}, 0) || sigprocmask(SIG_BLOCK, &given, 0))
        return 0;
    sigdelset(&given, SIGCHLD);
    told(0, 0); /* forgets what came for other children */
    pid_t pid = fork();
    if (pid == 0) {
        raise(SIGSTOP);
        shared[0] = 1;
        if (sigwait(&given, &signal) || signal != SIGUSR1)
            _exit(25);
        shared[0] = 2;
        _exit(10);
    }
    if (waitpid(pid, &status, WUNTRACED) != pid || !WIFSTOPPED(status) || WSTOPSIG(status) != SIGSTOP || shared[0])
        return 0;
    if (!told(pid, CLD_STOPPED))
        return 0;
    if (kill(pid, SIGCONT) || waitpid(pid, &status, WCONTINUED) != pid || !WIFCONTINUED(status))
        return 0;
    if (!told(pid, CLD_CONTINUED))
        return 0;
    while (shared[0] != 1)
        usleep(1000);
    if (kill(pid, SIGSTOP) || waitpid(pid, &status, WUNTRACED) != pid || !WIFSTOPPED(status))
        return 0;
    if (kill(pid, SIGUSR1) || usleep(50000) || shared[0] != 1)
        return 0;
    return kill(pid, SIGCONT) == 0 && ended_with(pid) == 10 && shared[0] == 2;
}

/* The fork fails before, while or after it saves a deep stack, depending on how
 * much is left, and each caller goes on with its locals. */
static int forks_without_memory(void)
{
    enum { CHUNKS = 5, CHUNK = 65536 };
    void *chunks[CHUNKS];
    for (int i = 0; i < CHUNKS; i++)
        if ((chunks[i] = mmap(0, CHUNK, PROT_READ, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0)) == MAP_FAILED)
            return 0;
    for (size_t size = 64 << 20; size >= CHUNK; size /= 2)
        while (mmap(0, size, PROT_READ, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0) != MAP_FAILED)
            ;
    for (int i = 0; i < CHUNKS; i++) {
        errno = 0;
        if (fork_deep(1500, 0) != -2 || errno != ENOMEM || munmap(chunks[i], CHUNK))
            return 0;
    }
    return 1;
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
    if (!stopped_child())
        return fail("a child that is stopped and goes on");

    /* Its parent waits already, and still sees what it stored last. */
    int status;
    pid = fork();
    if (pid == 0) {
        usleep(20000);
        shared[0] = 77;
        raise(SIGTERM);
    }
    if (waitpid(pid, &status, 0) != pid || !WIFSIGNALED(status) || WTERMSIG(status) != SIGTERM || shared[0] != 77)
        return fail("a child that a signal ends");
    struct shmid_ds memory;
    if (shmctl(id, IPC_STAT, &memory) || memory.shm_nattch != 1)
        return fail("an ended child holds on to shared memory");
    if (waitpid(-1, 0, 0) != -1 || errno != ECHILD)
        return fail("a child is left");
    if (!forks_without_memory())
        return fail("a fork without memory");
    puts("FORK_PASS");
    return 0;
}
