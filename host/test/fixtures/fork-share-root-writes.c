#include <pthread.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

#define PAGE 65536
#define PAGES 128
#define ROUNDS 4

static volatile unsigned char *heap;
static atomic_int reading;
static atomic_int sleeping;
static atomic_int done;
static int parked;

static int reap(pid_t pid) {
    int status = -1;
    if (pid <= 0 || waitpid(pid, &status, 0) != pid || !WIFEXITED(status)) return -1;
    return WEXITSTATUS(status);
}

static long torn(unsigned char expected) {
    long count = 0;
    for (size_t i = 0; i < (size_t)PAGES * PAGE; i++) count += heap[i] != expected;
    return count;
}

/* Reads every byte in a loop with no store and no syscall. */
static void *reader(void *expected) {
    long count = 0;
    atomic_store(&reading, 1);
    while (!atomic_load(&done)) count += torn((unsigned char)(long)expected);
    return (void *)count;
}

/* Sleeps in memory.atomic.wait with no syscall. */
static void *sleeper(void *unused) {
    atomic_store(&sleeping, 1);
    while (!atomic_load(&done)) __builtin_wasm_memory_atomic_wait32(&parked, 0, -1);
    return NULL;
}

static int child(unsigned char expected, int ready, int release) {
    pthread_t threads[2];
    void *count = (void *)1;
    char byte = 1;
    if (pthread_create(&threads[0], NULL, reader, (void *)(long)expected)) return 2;
    if (pthread_create(&threads[1], NULL, sleeper, NULL)) return 3;
    while (!atomic_load(&reading) || !atomic_load(&sleeping)) usleep(1000);
    if (write(ready, &byte, 1) != 1 || read(release, &byte, 1) != 1) return 4;
    atomic_store(&done, 1);
    parked = 1;
    __builtin_wasm_memory_atomic_notify(&parked, 1);
    if (pthread_join(threads[0], &count) || pthread_join(threads[1], NULL)) return 5;
    return count == NULL && torn(expected) == 0 ? 42 : 6;
}

int main(void) {
    int good = 0, kept = 1;
    heap = malloc((size_t)PAGES * PAGE);
    for (int round = 0; round < ROUNDS; round++) {
        int ready[2], release[2];
        char byte = 1;
        if (pipe(ready) || pipe(release)) return 2;
        memset((void *)heap, round + 1, (size_t)PAGES * PAGE);
        pid_t pid = fork();
        if (pid == 0) _exit(child(round + 1, ready[1], release[0]));
        if (read(ready[0], &byte, 1) != 1) return 3;
        for (size_t page = 0; page < PAGES; page++) memset((void *)(heap + page * PAGE), round + 101, PAGE);
        if (write(release[1], &byte, 1) != 1) return 4;
        good += reap(pid) == 42;
        kept &= torn(round + 101) == 0;
        close(ready[0]); close(ready[1]); close(release[0]); close(release[1]);
    }
    printf("parent good=%d kept=%d\n", good, kept);
    return !(good == ROUNDS && kept);
}
