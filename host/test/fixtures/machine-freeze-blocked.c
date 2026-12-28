/*
 * Every thread blocks in a different call with no timeout: a read on
 * standard input, a condition wait, a poll on an empty pipe, a wait for a
 * child, and the child's own read. host/test/machine-freeze.test.ts
 * freezes and thaws the machine, then sends one line. A freeze ends each of
 * these calls to reach its thread, so each call must run again unseen: any
 * error it reports here fails the test.
 */
#include <errno.h>
#include <poll.h>
#include <pthread.h>
#include <stdio.h>
#include <sys/wait.h>
#include <unistd.h>

static pthread_mutex_t lock = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t released = PTHREAD_COND_INITIALIZER;
static int release;
static int ready[2];
static int child_gate[2];

static void *wait_condition(void *unused)
{
    (void)unused;
    pthread_mutex_lock(&lock);
    while (!release) {
        int error = pthread_cond_wait(&released, &lock);
        if (error != 0) printf("condition error %d\n", error);
    }
    pthread_mutex_unlock(&lock);
    return NULL;
}

static void *wait_pipe(void *unused)
{
    struct pollfd fd = { .fd = ready[0], .events = POLLIN };

    (void)unused;
    if (poll(&fd, 1, -1) != 1) printf("poll error %d\n", errno);
    return NULL;
}

static void *wait_child(void *child)
{
    int status = -1;

    if (waitpid(*(pid_t *)child, &status, 0) < 0) printf("waitpid error %d\n", errno);
    if (status != 0) printf("child status %d\n", status);
    return NULL;
}

int main(void)
{
    pthread_t threads[3];
    char line[8];
    pid_t child;

    setvbuf(stdout, NULL, _IOLBF, 0);
    if (pipe(ready) != 0 || pipe(child_gate) != 0) return 1;
    child = fork();
    if (child < 0) return 1;
    if (child == 0) {
        char byte;
        close(child_gate[1]);
        _exit(read(child_gate[0], &byte, 1) == 1 ? 0 : 1);
    }
    close(child_gate[0]);
    if (pthread_create(&threads[0], NULL, wait_condition, NULL) != 0
        || pthread_create(&threads[1], NULL, wait_pipe, NULL) != 0
        || pthread_create(&threads[2], NULL, wait_child, &child) != 0) return 1;
    printf("blocked\n");
    if (read(0, line, sizeof line) <= 0) printf("read error %d\n", errno);
    pthread_mutex_lock(&lock);
    release = 1;
    pthread_cond_signal(&released);
    pthread_mutex_unlock(&lock);
    if (write(ready[1], "x", 1) != 1 || write(child_gate[1], "x", 1) != 1) return 1;
    for (int index = 0; index < 3; index++) pthread_join(threads[index], NULL);
    printf("released\n");
    return 0;
}
