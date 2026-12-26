/*
 * A vfork child is killed while it computes and makes no system call.
 *
 * The child publishes its PID to a sibling pthread of the parent, then
 * computes for ever in memory it shares with the parent. The sibling sends
 * SIGKILL. The parent may go on only once the child has provably stopped.
 * Where an engine gives no such proof, Kandelo ends the parent too. Where the
 * child leaves its loop by itself and says so, the parent goes on and checks
 * here that the child no longer writes.
 */
#include <errno.h>
#include <pthread.h>
#include <sched.h>
#include <signal.h>
#include <stddef.h>
#include <sys/wait.h>
#include <unistd.h>

static int child_ready[2];
static int killer_started[2];
static volatile unsigned compute_sink;

static void write_all(int fd, const void *buffer, size_t length) {
    const char *bytes = buffer;
    while (length > 0) {
        ssize_t written = write(fd, bytes, length);
        if (written < 0 && errno == EINTR) continue;
        if (written <= 0) _exit(120);
        bytes += written;
        length -= (size_t)written;
    }
}

static void read_all(int fd, void *buffer, size_t length) {
    char *bytes = buffer;
    while (length > 0) {
        ssize_t count = read(fd, bytes, length);
        if (count < 0 && errno == EINTR) continue;
        if (count <= 0) _exit(121);
        bytes += count;
        length -= (size_t)count;
    }
}

#define MARKER(text) write_all(STDOUT_FILENO, text, sizeof(text) - 1)

static void *kill_compute_borrower(void *argument) {
    (void)argument;
    write_all(killer_started[1], "R", 1);
    pid_t pid;
    read_all(child_ready[0], &pid, sizeof(pid));

    if (kill(pid, SIGKILL) != 0) _exit(91);
    MARKER("KILLER_SENT_SIGKILL\n");

    // This thread ends with its process, however that ends.
    for (;;) pause();
}

int main(void) {
    MARKER("VFORK_EXTERNAL_SIGNAL_BEGIN\n");

    if (pipe(child_ready) != 0 || pipe(killer_started) != 0) return 1;
    pthread_t killer;
    if (pthread_create(&killer, NULL, kill_compute_borrower, NULL) != 0) {
        return 2;
    }
    char ready;
    read_all(killer_started[0], &ready, 1);
    MARKER("KILLER_THREAD_READY\n");

    pid_t pid = vfork();
    if (pid < 0) return 3;
    if (pid == 0) {
        pid_t self = getpid();
        MARKER("CHILD_COMPUTE_LOOP\n");
        write_all(child_ready[1], &self, sizeof(self));

        // No system call follows. That the host ended the Worker is not
        // proof that this loop has stopped.
        for (;;) compute_sink++;
    }

    MARKER("PARENT_RESUMED\n");
    unsigned computed = compute_sink;
    int status;
    if (waitpid(pid, &status, 0) != pid) return 4;
    if (!WIFSIGNALED(status) || WTERMSIG(status) != SIGKILL) return 5;
    // A loop that still ran would add thousands in this many system calls.
    for (int call = 0; call < 1000; call++) sched_yield();
    if (compute_sink != computed) return 6;
    MARKER("CHILD_HAS_STOPPED\n");
    return 0;
}
