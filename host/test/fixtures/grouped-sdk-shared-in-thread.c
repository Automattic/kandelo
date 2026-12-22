/* WHY C: the probe shares memory and makes these calls the way C programs
 * do, through musl and the grouped SDK's translation.
 *
 * Two processes of one memory group share an anonymous mapping and a mapped
 * /tmp file while they make calls the in-thread kernel runs. Each store must
 * be visible to the peer as soon as a pipe byte says so, whether the program
 * stored it or a read() did, and a read() into a read-only shared page must
 * still fail. The test checks that the calls ran in-thread. */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/wait.h>
#include <unistd.h>
#define P 65536
#define ROUNDS 100
#define CHECK(e) do { if (!(e)) { fprintf(stderr, "FAIL %d errno=%d: %s\n", __LINE__, errno, #e); _exit(1); } } while (0)
static void put(int fd) { CHECK(write(fd, "x", 1) == 1); }
static void take(int fd) { char c; CHECK(read(fd, &c, 1) == 1 && c == 'x'); }
int main(void) {
    volatile int *memory = mmap(NULL, 2 * P, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
    CHECK(memory != MAP_FAILED);
    int file = open("/tmp/grouped-shared-in-thread", O_RDWR | O_CREAT | O_EXCL, 0600);
    CHECK(file >= 0 && ftruncate(file, P) == 0);
    volatile int *mapped = mmap(NULL, P, PROT_READ | PROT_WRITE, MAP_SHARED, file, 0);
    CHECK(mapped != MAP_FAILED);
    char *readonly = mmap(NULL, P, PROT_READ, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
    CHECK(readonly != MAP_FAILED);

    pid_t self = getpid();
    for (int i = 0; i < 1000; i++) CHECK(getpid() == self);

    int to[2], from[2], data[2];
    CHECK(pipe(to) == 0 && pipe(from) == 0 && pipe(data) == 0);
    /* A buffer that crosses two shared pages, filled by read() in-thread. */
    char pattern[64], *across = (char *)memory + P - 32;
    memset(pattern, 'q', sizeof pattern);
    CHECK(write(data[1], pattern, sizeof pattern) == (ssize_t)sizeof pattern);
    CHECK(read(data[0], across, sizeof pattern) == (ssize_t)sizeof pattern);
    CHECK(write(data[1], "z", 1) == 1);
    CHECK(read(data[0], readonly, 1) == -1 && errno == EFAULT);
    CHECK(readonly[0] == 0);

    pid_t child = fork();
    CHECK(child >= 0);
    if (child == 0) {
        CHECK(close(to[1]) == 0 && close(from[0]) == 0);
        CHECK(memcmp(across, pattern, sizeof pattern) == 0);
        for (int i = 1; i <= ROUNDS; i++) {
            take(to[0]);
            CHECK(memory[0] == i && mapped[0] == -i);
            memory[1] = 1000 + i;
            mapped[1] = 2000 + i;
            put(from[1]);
        }
        _exit(23);
    }
    CHECK(close(to[0]) == 0 && close(from[1]) == 0);
    for (int i = 1; i <= ROUNDS; i++) {
        memory[0] = i;
        mapped[0] = -i;
        put(to[1]);
        take(from[0]);
        CHECK(memory[1] == 1000 + i && mapped[1] == 2000 + i);
    }
    int status = 0;
    CHECK(waitpid(child, &status, 0) == child && WIFEXITED(status) && WEXITSTATUS(status) == 23);
    /* The descriptor sees the mapping's stores: its bytes are the same frames. */
    int stored[2];
    CHECK(pread(file, stored, sizeof stored, 0) == (ssize_t)sizeof stored);
    CHECK(stored[0] == -ROUNDS && stored[1] == 2000 + ROUNDS);
    CHECK(close(file) == 0 && unlink("/tmp/grouped-shared-in-thread") == 0);
    printf("grouped-sdk-shared-in-thread PASS\n");
    return 0;
}
