/* With KANDELO_TEST_DIRECT_EXIT_HOLDING_LOCK=1 (Node), the process Worker
 * ends outright inside its first direct clock_gettime, holding the kernel
 * lock, once the kernel Worker sleeps waiting for that lock. A second thread
 * keeps the kernel Worker entering the kernel, so its call has to be one that
 * the in-thread kernel does not serve (the list in
 * crates/kernel/src/wasm_api/direct.rs). Were it served there, the thread's own
 * Worker would wait for the lock in place of the kernel Worker, and the test
 * would report another message. See
 * host/node/test/worker-supervisor-dead-holder.test.ts. */
#include <pthread.h>
#include <sched.h>
#include <stdatomic.h>
#include <stdio.h>
#include <sys/wait.h>
#include <time.h>

static atomic_int spinning;

static void *spin(void *arg) {
    (void)arg;
    for (;;) {
        waitpid(-1, NULL, WNOHANG);
        atomic_store(&spinning, 1);
    }
    return NULL;
}

int main(void) {
    pthread_t thread;
    if (pthread_create(&thread, NULL, spin, NULL) != 0) return 1;
    /* A starting thread makes in-thread calls too, and could be the one that
     * waits for the lock. */
    while (!atomic_load(&spinning)) sched_yield();
    struct timespec ts;
    for (;;) clock_gettime(CLOCK_MONOTONIC, &ts);
    return 0;
}
