#define _GNU_SOURCE
#include <assert.h>
#include <errno.h>
#include <pthread.h>
#include <stdio.h>
#include <sys/syscall.h>
#include <unistd.h>

static pthread_barrier_t ready;
static pid_t tids[2];

static void *worker(void *arg)
{
    pid_t *tid = arg;
    *tid = syscall(SYS_gettid);
    assert(*tid > 0);
    if (tid == &tids[1])
        assert(pthread_detach(pthread_self()) == 0);
    pthread_barrier_wait(&ready);
    return NULL;
}

int main(void)
{
    pthread_t thread;
    pthread_attr_t attr;
    assert(pthread_barrier_init(&ready, NULL, 3) == 0);
    assert(pthread_attr_init(&attr) == 0);
    assert(pthread_attr_setdetachstate(&attr, PTHREAD_CREATE_DETACHED) == 0);
    assert(pthread_create(&thread, &attr, worker, &tids[0]) == 0);
    assert(pthread_create(&thread, NULL, worker, &tids[1]) == 0);
    assert(pthread_attr_destroy(&attr) == 0);
    pthread_barrier_wait(&ready);

    /* A worker returning from its start routine still has libc teardown ahead.
     * Wait for both kernel tasks to exit before reporting success. */
    for (int i = 0; i < 2; i++) {
        while (syscall(SYS_tkill, tids[i], 0) == 0)
            usleep(1000);
        assert(errno == ESRCH);
    }
    assert(pthread_barrier_destroy(&ready) == 0);
    puts("grouped-sdk-pthread-detached PASS");
    return 0;
}
