/*
 * Threads asleep in the kernel when their process is killed.
 *
 * Eight threads each read one byte the main thread provides, then block
 * reading a pipe nobody writes, as does the main thread. On a kernel with
 * direct syscalls a pipe read runs in the calling thread's own Worker, so
 * the first reads are counted there and the blocked ones sleep there. The
 * host test (host/node/test/node-owned-jobs.test.ts) cancels the job and requires
 * each thread to unwind and acknowledge its fence, rather than be terminated.
 */
#include <pthread.h>
#include <stdio.h>
#include <unistd.h>

#define THREADS 8

static int go[2], ready[2], never[2];

static void *park(void *arg) {
    char byte;
    (void)arg;
    if (read(go[0], &byte, 1) != 1) return NULL;
    if (write(ready[1], &byte, 1) != 1) return NULL;
    read(never[0], &byte, 1);
    return NULL;
}

int main(void) {
    pthread_t threads[THREADS];
    char bytes[THREADS] = {0};
    if (pipe(go) || pipe(ready) || pipe(never)) {
        perror("pipe");
        return 1;
    }
    for (int i = 0; i < THREADS; i++) {
        if (pthread_create(&threads[i], NULL, park, NULL) != 0) {
            perror("pthread_create");
            return 1;
        }
    }
    if (write(go[1], bytes, THREADS) != THREADS) return 1;
    for (int got = 0; got < THREADS;) {
        ssize_t n = read(ready[0], bytes, THREADS - got);
        if (n <= 0) return 1;
        got += (int)n;
    }
    printf("PARKED %d\n", THREADS);
    fflush(stdout);
    read(never[0], bytes, 1);
    return 0;
}
