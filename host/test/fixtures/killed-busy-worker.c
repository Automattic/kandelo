/*
 * Retire a thread that never makes another system call (issue #2127).
 *
 * The parent spawns this program again in one of these modes, waits until
 * the child says it is about to stop making system calls, sends SIGKILL to
 * its process group and reports the wait status:
 *
 *   loop         the main thread computes forever in a loop
 *   recursion    the main thread computes for ages in calls, without a loop
 *   thread-loop  a pthread computes forever while the main thread sleeps
 *   wait         the main thread sleeps in a raw memory.atomic.wait32
 *   fork         a fork child computes forever in the function that forked
 *   side-module  the main thread computes forever in a dlopened library
 *
 * In three more nothing is killed. The process ends or is replaced while
 * one of its threads computes forever:
 *
 *   exec         the main thread replaces the program, a pthread computes
 *   thread-exec  a pthread replaces the program, the main thread computes
 *   thread-exit  a pthread exits the process, the main thread computes
 *
 * And one is killed just after exec has replaced its program, while exec waits
 * for the thread that computes. The parent waits for it at once, so nothing of
 * the process is left when its new program would start:
 *
 *   exec-killed  as `exec`
 *
 * Built with -DFORKS it has only `fork`, with -DLOADS only `side-module`,
 * and with -DLIBRARY it is that library. With -DLINKED it has only
 * `shared-library`, the same as `side-module` for a program that is linked
 * against the library.
 */
#ifdef LIBRARY
#include <stdint.h>
/* Initialised data gives the library a start function, for which the loader
 * compiles it a second time on WebKit (host/src/program/dylink.ts, withDeferredStart). */
uint32_t library_seed = 1;
void library_compute_forever(void (*ready)(void)) {
    ready();
    uint32_t x = library_seed;
    for (;;) {
        x = x * 1664525u + 1013904223u;
        __asm__ volatile("" : "+r"(x));
    }
}
#else
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <signal.h>
#include <spawn.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

extern char **environ;

/* The child's end of a pipe that exec closes. */
enum { REPLACED_FD = 9 };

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

/* About 2^200 calls, never more than 200 deep. */
__attribute__((noinline)) static uint32_t compute_in_calls(uint32_t depth) {
    __asm__ volatile("" : "+r"(depth));
    if (depth == 0) return 1;
    uint32_t left = compute_in_calls(depth - 1);
    __asm__ volatile("" : "+r"(left));
    return left ^ compute_in_calls(depth - 1);
}

static void *compute_thread(void *unused) {
    (void)unused;
    say_ready();
    compute_forever();
    return NULL;
}

#if defined(FORKS)
/* The child resumes in this frame, so its loop is in the code that resumes
 * the frame. */
__attribute__((noinline)) static int fork_and_compute(void) {
    uint32_t x = 1;
    pid_t pid = fork();
    if (pid < 0) return 2;
    if (pid > 0) {
        for (;;) pause();
    }
    say_ready();
    for (;;) {
        x = x * 1664525u + 1013904223u;
        __asm__ volatile("" : "+r"(x));
    }
}

static int child(const char *mode) {
    return strcmp(mode, "fork") == 0 ? fork_and_compute() : 3;
}
#elif defined(LINKED)
void library_compute_forever(void (*ready)(void));
static int child(const char *mode) {
    if (strcmp(mode, "shared-library") != 0) return 3;
    library_compute_forever(say_ready);
    return 3;
}
#elif defined(LOADS)
static int child(const char *mode) {
    if (strcmp(mode, "side-module") != 0) return 3;
    void *library = dlopen("/lib/libcompute.so", RTLD_NOW);
    if (library == NULL) return 2;
    void (*compute)(void (*)(void)) =
        (void (*)(void (*)(void)))dlsym(library, "library_compute_forever");
    if (compute == NULL) return 2;
    compute(say_ready);
    return 3;
}
#else
static void *exec_thread(void *unused) {
    (void)unused;
    usleep(300 * 1000);
    execl("/bin/probe", "probe", "child", "replaced", (char *)NULL);
    _exit(4);
}

static void *exit_thread(void *unused) {
    (void)unused;
    usleep(300 * 1000);
    exit(0);
}

static int child(const char *mode) {
    pthread_t thread;
    if (strcmp(mode, "loop") == 0) {
        say_ready();
        compute_forever();
    } else if (strcmp(mode, "recursion") == 0) {
        say_ready();
        return (int)compute_in_calls(200);
    } else if (strcmp(mode, "thread-loop") == 0) {
        if (pthread_create(&thread, NULL, compute_thread, NULL) != 0) return 2;
        for (;;) pause();
    } else if (strcmp(mode, "exec") == 0 || strcmp(mode, "exec-killed") == 0) {
        /* A child of the embedder has none. */
        (void)fcntl(REPLACED_FD, F_SETFD, FD_CLOEXEC);
        if (pthread_create(&thread, NULL, compute_thread, NULL) != 0) return 2;
        usleep(300 * 1000);
        execl("/bin/probe", "probe", "child", "replaced", (char *)NULL);
        return 4;
    } else if (strcmp(mode, "thread-exec") == 0 || strcmp(mode, "thread-exit") == 0) {
        void *(*run)(void *) = strcmp(mode, "thread-exec") == 0 ? exec_thread : exit_thread;
        if (pthread_create(&thread, NULL, run, NULL) != 0) return 2;
        say_ready();
        compute_forever();
    } else if (strcmp(mode, "replaced") == 0) {
        return 0;
    } else if (strcmp(mode, "wait") == 0) {
        say_ready();
        for (;;) __builtin_wasm_memory_atomic_wait32(&never_notified, 0, -1);
    }
    return 3;
}
#endif

int main(int argc, char **argv) {
    if (argc == 3 && strcmp(argv[1], "child") == 0) return child(argv[2]);
    if (argc != 2) return 2;

    int ready[2], replaced[2];
    if (pipe(ready) != 0 || pipe(replaced) != 0) return 4;
    posix_spawn_file_actions_t actions;
    posix_spawn_file_actions_init(&actions);
    posix_spawn_file_actions_adddup2(&actions, ready[1], 1);
    posix_spawn_file_actions_adddup2(&actions, replaced[1], REPLACED_FD);
    posix_spawn_file_actions_addclose(&actions, ready[0]);
    posix_spawn_file_actions_addclose(&actions, ready[1]);
    posix_spawn_file_actions_addclose(&actions, replaced[0]);
    posix_spawn_file_actions_addclose(&actions, replaced[1]);
    /* The child's stdout is the pipe; the parent alone reports. */
    posix_spawnattr_t attributes;
    posix_spawnattr_init(&attributes);
    posix_spawnattr_setflags(&attributes, POSIX_SPAWN_SETPGROUP);
    posix_spawnattr_setpgroup(&attributes, 0);
    char *child_argv[] = {argv[0], "child", argv[1], NULL};
    pid_t pid;
    int error = posix_spawn(&pid, "/bin/probe", &actions, &attributes, child_argv, environ);
    if (error != 0) {
        fprintf(stderr, "spawn: %s\n", strerror(error));
        return 5;
    }
    close(ready[1]);
    close(replaced[1]);
    char byte;
    if (read(ready[0], &byte, 1) != 1 || byte != 'r') return 6;
    /* The byte is written just before the child stops making calls. Give it
     * time to get there; a kill that arrives earlier only makes this test
     * easier to pass. */
    if (strcmp(argv[1], "exec-killed") != 0) usleep(300 * 1000);
    else if (read(replaced[0], &byte, 1) != 0) return 10;
    int ends = strcmp(argv[1], "exec") == 0 || strncmp(argv[1], "thread-ex", 9) == 0;
    if (!ends && kill(-pid, SIGKILL) != 0) return 7;
    int status;
    pid_t waited;
    while ((waited = waitpid(pid, &status, 0)) < 0 && errno == EINTR) {}
    if (waited != pid) return 8;
    if (ends ? !WIFEXITED(status) || WEXITSTATUS(status) != 0
                 : !WIFSIGNALED(status) || WTERMSIG(status) != SIGKILL) return 9;
    puts("gone");
    return 0;
}
#endif
