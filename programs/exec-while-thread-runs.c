/*
 * exec-while-thread-runs.c — exec while another thread runs guest code.
 *
 * Each round forks a child that starts a thread and then execs
 * /bin/exec-child. In the first rounds the thread alternates between
 * computing and a syscall, so when exec commits it is usually computing,
 * not blocked in the kernel. Its next syscall comes from the replaced
 * image, and the kernel must answer it by ending the thread, as Linux ends
 * every other thread of a process that execs. In the later rounds the
 * thread keeps creating threads, so exec usually commits while its clone
 * waits for the new thread to start; the clone's answer must end it too.
 * In the last rounds the thread waits on a condition variable nobody
 * signals, or in recv or poll for bytes on a socket nobody writes, so exec
 * commits while it is asleep in the kernel and exec must wake it to end it,
 * whichever path its wait took.
 * Prints the slowest round so the test can check that exec does not wait
 * out the host's retirement limit for that thread.
 */
#include <poll.h>
#include <pthread.h>
#include <stdio.h>
#include <sys/socket.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

enum { ROUNDS = 12 };

static void *compute(void *arg) {
    (void)arg;
    for (;;) {
        volatile unsigned long sum = 0;
        for (unsigned long i = 0; i < 20000000UL; ++i) sum += i;
        getppid();
    }
    return NULL;
}

static void *idle(void *arg) {
    return arg;
}

static void *spawn(void *arg) {
    (void)arg;
    for (;;) {
        pthread_t thread;
        if (pthread_create(&thread, NULL, idle, NULL) == 0) pthread_join(thread, NULL);
    }
    return NULL;
}

static pthread_mutex_t park_lock = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t never = PTHREAD_COND_INITIALIZER;

static void *park(void *arg) {
    pthread_mutex_lock(&park_lock);
    for (;;) pthread_cond_wait(&never, &park_lock);
    return arg;
}

static void *receive(void *arg) {
    int fds[2];
    char byte;
    if (socketpair(AF_UNIX, SOCK_STREAM, 0, fds) != 0) _exit(4);
    for (;;) recv(fds[0], &byte, 1, 0);
    return arg;
}

static void *wait_ready(void *arg) {
    int fds[2];
    if (socketpair(AF_UNIX, SOCK_STREAM, 0, fds) != 0) _exit(4);
    struct pollfd entry = { fds[0], POLLIN, 0 };
    for (;;) poll(&entry, 1, 60 * 1000);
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
            void *(*body)(void *) = round < ROUNDS / 3 ? compute
                : round < 2 * ROUNDS / 3 ? spawn
                : round % 4 == 1 ? receive
                : round % 4 == 3 ? wait_ready : park;
            if (pthread_create(&thread, NULL, body, NULL) != 0) _exit(2);
            struct timespec pause = { 0, 20 * 1000 * 1000 };
            nanosleep(&pause, NULL);
            char *argv[] = { "exec-child", NULL };
            char *envp[] = { NULL };
            execve("/bin/exec-child", argv, envp);
            _exit(3);
        }
        int status = 0;
        if (waitpid(pid, &status, 0) != pid) {
            perror("waitpid");
            return 4;
        }
        if (!WIFEXITED(status) || WEXITSTATUS(status) != 42) {
            fprintf(stderr, "round %d: child status 0x%x\n", round, status);
            return 5;
        }
        double elapsed = now_ms() - start;
        if (elapsed > slowest) slowest = elapsed;
    }
    printf("exec-while-thread-runs rounds=%d slowest_ms=%.0f\n", ROUNDS, slowest);
    return 0;
}
