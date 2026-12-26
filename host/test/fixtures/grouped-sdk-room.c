// A process that has been waited for has nothing left: its parent finds the
// room that it had in the group, for another child, for pages and for a thread.
#include <errno.h>
#include <pthread.h>
#include <stdio.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/wait.h>
#include <unistd.h>

enum { ROUNDS = 25, PAGE = 65536 };

static int take(int pages) {
    char *memory = mmap(NULL, (size_t)pages * PAGE, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (memory == MAP_FAILED) return -1;
    for (int page = 0; page < pages; page++) memory[(size_t)page * PAGE] = 1;
    return munmap(memory, (size_t)pages * PAGE);
}

static void *thread(void *argument) { return argument; }

#define CHECK(what) do { if (!(what)) { \
    fprintf(stderr, "round %d: %s: %s\n", round, #what, strerror(errno)); return 1; } } while (0)

int main(void) {
    for (int round = 0; round < ROUNDS; round++) {
        // The group has room for one more process, and not for the pages of
        // this one and the last one together.
        pid_t child = fork();
        CHECK(child >= 0);
        if (child == 0) _exit(take(150) == 0 ? 7 : 8);
        int status;
        CHECK(waitpid(child, &status, 0) == child);
        CHECK(WIFEXITED(status) && WEXITSTATUS(status) == 7);
        if (round % 3 == 1) CHECK(take(280) == 0);
        if (round % 3 == 2) {
            pthread_t id;
            void *result;
            CHECK((errno = pthread_create(&id, NULL, thread, &status)) == 0);
            CHECK(pthread_join(id, &result) == 0 && result == &status);
        }
    }
    printf("grouped-sdk-room PASS %d\n", ROUNDS);
    return 0;
}
