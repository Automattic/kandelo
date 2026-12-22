/*
 * Kill a thread that never makes another system call (issue #2127).
 *
 * The parent spawns this program again in one of these modes, waits until
 * the child says it is about to stop making system calls, sends SIGKILL and
 * reports the wait status:
 *
 *   loop         the main thread computes forever
 *   thread-loop  a pthread computes forever while the main thread sleeps
 *   wait         the main thread sleeps in a raw memory.atomic.wait32
 *
 * In a fourth mode, `exec`, nothing is killed: a pthread computes forever
 * and the main thread replaces the program, which retires the pthread.
 */
#include <errno.h>
#include <pthread.h>
#include <signal.h>
#include <spawn.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

extern char **environ;

static int never_notified;

static void say_ready(void) {
    (void)!write(1, "r", 1);
}

/* No system call, memory access or call in the loop: nothing but the loop
 * itself can bring this thread back. */
__attribute__((noinline)) static void compute_forever(void) {
    uint32_t x = 1;
    for (;;) {
        x = x * 1664525u + 1013904223u;
        __asm__ volatile("" : "+r"(x));
    }
}

static void *compute_thread(void *unused) {
    (void)unused;
    say_ready();
    compute_forever();
    return NULL;
}

static int child(const char *mode) {
    if (strcmp(mode, "loop") == 0) {
        say_ready();
        compute_forever();
    } else if (strcmp(mode, "thread-loop") == 0) {
        pthread_t thread;
        if (pthread_create(&thread, NULL, compute_thread, NULL) != 0) return 2;
        for (;;) pause();
    } else if (strcmp(mode, "exec") == 0) {
        pthread_t thread;
        if (pthread_create(&thread, NULL, compute_thread, NULL) != 0) return 2;
        usleep(300 * 1000);
        execl("/bin/probe", "probe", "child", "replaced", (char *)NULL);
        return 4;
    } else if (strcmp(mode, "replaced") == 0) {
        return 0;
    } else if (strcmp(mode, "wait") == 0) {
        say_ready();
        for (;;) __builtin_wasm_memory_atomic_wait32(&never_notified, 0, -1);
    }
    return 3;
}

int main(int argc, char **argv) {
    if (argc == 3 && strcmp(argv[1], "child") == 0) return child(argv[2]);
    if (argc != 2) return 2;

    int ready[2];
    if (pipe(ready) != 0) return 4;
    posix_spawn_file_actions_t actions;
    posix_spawn_file_actions_init(&actions);
    posix_spawn_file_actions_adddup2(&actions, ready[1], 1);
    posix_spawn_file_actions_addclose(&actions, ready[0]);
    posix_spawn_file_actions_addclose(&actions, ready[1]);
    /* The child's stdout is the pipe; the parent alone reports. */
    char *child_argv[] = {argv[0], "child", argv[1], NULL};
    pid_t pid;
    int error = posix_spawn(&pid, "/bin/probe", &actions, NULL, child_argv, environ);
    if (error != 0) {
        fprintf(stderr, "spawn: %s\n", strerror(error));
        return 5;
    }
    close(ready[1]);
    char byte;
    if (read(ready[0], &byte, 1) != 1 || byte != 'r') return 6;
    /* The byte is written just before the child stops making calls. Give it
     * time to get there; a kill that arrives earlier only makes this test
     * easier to pass. */
    usleep(300 * 1000);
    int replaces = strcmp(argv[1], "exec") == 0;
    if (!replaces && kill(pid, SIGKILL) != 0) return 7;
    int status;
    pid_t waited;
    while ((waited = waitpid(pid, &status, 0)) < 0 && errno == EINTR) {}
    if (waited != pid) return 8;
    if (replaces ? !WIFEXITED(status) || WEXITSTATUS(status) != 0
                 : !WIFSIGNALED(status) || WTERMSIG(status) != SIGKILL) return 9;
    puts("gone");
    return 0;
}
