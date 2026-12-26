/* A program that may have two threads beside its main one, by its build
 * (--kandelo-thread-slots 2). One more fails with EAGAIN and leaves the
 * program as it was; when a thread was joined there is room at once. */
#include <errno.h>
#include <pthread.h>
#include <semaphore.h>
#include <stdio.h>
#include <stdlib.h>

#define CHECK(e) do { if (!(e)) { printf("FAIL line %d: %s\n", __LINE__, #e); exit(1); } } while (0)

static sem_t started, finish;
static __thread int fresh = 7;

static void *run(void *argument) {
    CHECK(fresh == 7);
    fresh = 8;
    sem_post(&started);
    while (sem_wait(&finish) != 0) {}
    return argument;
}

int main(void) {
    pthread_t threads[2], extra;
    void *result;
    CHECK(sem_init(&started, 0, 0) == 0 && sem_init(&finish, 0, 0) == 0);
    for (int round = 0; round < 20; round++) {
        for (int i = 0; i < 2; i++) CHECK(pthread_create(&threads[i], NULL, run, &threads[i]) == 0);
        for (int i = 0; i < 2; i++) sem_wait(&started);
        for (int i = 0; i < 5; i++) CHECK(pthread_create(&extra, NULL, run, NULL) == EAGAIN);
        for (int i = 0; i < 2; i++) sem_post(&finish);
        for (int i = 0; i < 2; i++) CHECK(pthread_join(threads[i], &result) == 0 && result == &threads[i]);
    }
    puts("THREAD_LIMIT_PASS");
    return 0;
}
