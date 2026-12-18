// A sibling thread keeps reading pages a fork shares while the main thread
// writes them. Each of the parent's copying breaks leaves its share of the
// old frame deferred until the reader passes a safe point; the reader's loop
// acknowledges that grace request and keeps running. An SDK checkpoint that
// parked on the request instead would never be resumed, and the join below
// would hang. Every byte the reader sees is one of the parent's values,
// never the child's.
#include <errno.h>
#include <pthread.h>
#include <sched.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

#define CHECK(test) do { if (!(test)) { fprintf(stderr,"FAIL line=%d errno=%d: %s\n",__LINE__,errno,#test); _exit(1); } } while (0)
#define PAGE 65536
#define PAGES 4
#define SPAN 4096

static unsigned char *buffer;
static atomic_int started, stop;
static atomic_uint foreign, passes;

static void *reader(void *argument) {
    (void)argument;
    unsigned char copy[SPAN];
    atomic_store(&started, 1);
    while (!atomic_load(&stop)) {
        for (int page = 0; page < PAGES; page++) {
            // A bulk copy translates its source span once.
            memcpy(copy, buffer + page * PAGE + PAGE - SPAN, SPAN);
            for (int at = 0; at < SPAN; at++)
                if (copy[at] != 'P' && copy[at] != 'Q') atomic_fetch_add(&foreign, 1);
        }
        atomic_fetch_add(&passes, 1);
    }
    return NULL;
}

int main(void) {
    buffer = aligned_alloc(PAGE, PAGES * PAGE);
    CHECK(buffer);
    memset(buffer, 'P', PAGES * PAGE);
    int go[2], done[2];
    CHECK(pipe(go) == 0 && pipe(done) == 0);
    pthread_t thread;
    CHECK(pthread_create(&thread, NULL, reader, NULL) == 0);
    while (!atomic_load(&started)) sched_yield();
    pid_t child = fork();
    CHECK(child >= 0);
    if (!child) {
        char byte;
        CHECK(read(go[0], &byte, 1) == 1);
        memset(buffer, 'C', PAGES * PAGE);
        for (int at = 0; at < PAGES * PAGE; at++) CHECK(buffer[at] == 'C');
        CHECK(write(done[1], "c", 1) == 1);
        _exit(0);
    }
    // While the child still shares every page, so each break copies.
    memset(buffer, 'Q', PAGES * PAGE);
    CHECK(write(go[1], "g", 1) == 1);
    char byte;
    CHECK(read(done[0], &byte, 1) == 1);
    int status;
    CHECK(waitpid(child, &status, 0) == child);
    CHECK(WIFEXITED(status) && WEXITSTATUS(status) == 0);
    unsigned before = atomic_load(&passes);
    while (atomic_load(&passes) < before + 2) sched_yield();
    atomic_store(&stop, 1);
    CHECK(pthread_join(thread, NULL) == 0);
    CHECK(atomic_load(&foreign) == 0);
    for (int at = 0; at < PAGES * PAGE; at++) CHECK(buffer[at] == 'Q');
    puts("grouped-sdk-copy-on-write-grace PASS");
    return 0;
}
