/* With KANDELO_TEST_DIRECT_EXIT_HOLDING_LOCK=1 (Node), the process Worker
 * ends outright inside its first direct clock_gettime, holding the kernel
 * lock, once the kernel Worker sleeps waiting for that lock. A second thread
 * keeps the kernel Worker entering the kernel with a call that always takes
 * the channel (getpgid is not in the in-thread kernel's table). See
 * host/test/worker-supervisor-dead-holder.test.ts. */
#include <pthread.h>
#include <stdio.h>
#include <time.h>
#include <unistd.h>

static void *spin(void *arg) {
    (void)arg;
    for (;;) getpgid(0);
    return NULL;
}

int main(void) {
    pthread_t thread;
    if (pthread_create(&thread, NULL, spin, NULL) != 0) return 1;
    struct timespec ts;
    for (;;) clock_gettime(CLOCK_MONOTONIC, &ts);
    return 0;
}
