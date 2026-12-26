/*
 * Two processes share anonymous memory and tell each other about it only
 * through calls the in-thread kernel may run (docs/in-thread-kernel.md), for
 * host/test/direct-shared-memory.test.ts and its browser counterpart.
 *
 * Each process has its own copy of a shared region, so the stores made before
 * a call must be visible to whoever learns of that call:
 *
 *   - a pipe byte announces 200 rounds of stores in each direction;
 *   - an flock()ed counter that both processes raise 500 times;
 *   - an fcntl() record lock doing the same;
 *   - read() into the shared region itself, announced through a pipe;
 *   - a store made just before a long nanosleep(), which the other side polls
 *     for with short ones, so nothing but the sleeps can carry it;
 *   - the same before a poll(), an epoll_wait() and a blocked read of a
 *     socket, an eventfd and a pipe, which end only once the store was seen;
 *   - stores to different parts of one page by both sides at once;
 *   - after a partial munmap() and an mremap(), what is left still works.
 *
 * Exits with a message naming the line of the first wrong result.
 */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/epoll.h>
#include <sys/eventfd.h>
#include <sys/file.h>
#include <sys/mman.h>
#include <sys/socket.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define PAGE 65536
#define ROUNDS 200
#define RAISES 500
#define CHECK(condition) do { if (!(condition)) { \
    fprintf(stderr, "%s line %d: %s (errno %d)\n", child ? "child" : "parent", __LINE__, #condition, errno); \
    _exit(1); } } while (0)

struct shared {
    volatile unsigned request[256];
    volatile unsigned reply[256];
    volatile unsigned flock_counter;
    volatile unsigned fcntl_counter;
    volatile unsigned char slots[2][256];
    char file[64];
    volatile unsigned before_sleep;
};

static int child;
static int to_child[2], to_parent[2], sockets[2], event;

static void tell(int fd) { CHECK(write(fd, "!", 1) == 1); }
static void hear(int fd) { char byte; CHECK(read(fd, &byte, 1) == 1 && byte == '!'); }

static long now_ms(void)
{
    struct timespec now;
    CHECK(clock_gettime(CLOCK_MONOTONIC, &now) == 0);
    return now.tv_sec * 1000 + now.tv_nsec / 1000000;
}

/* Poll the shared store with calls that say nothing else about it. */
static void await_store(struct shared *shared, unsigned value)
{
    long started = now_ms();
    while (shared->before_sleep != value) {
        CHECK(now_ms() - started < 1500);
        CHECK(nanosleep(&(struct timespec){ .tv_nsec = 5000000 }, NULL) == 0);
    }
}

/* The child blocks in each kind of wait right after a store. The parent ends
   the wait only when it has seen the store, so only the blocking call can have
   published it. */
static void stores_before_waits(struct shared *shared, int out, int in)
{
    enum { POLL = 1, EPOLL, SOCKET, EVENT, PIPE, END };
    int epoll = -1;
    if (child) {
        epoll = epoll_create1(0);
        struct epoll_event interest = { .events = EPOLLIN };
        CHECK(epoll >= 0 && epoll_ctl(epoll, EPOLL_CTL_ADD, sockets[1], &interest) == 0);
    }
    for (unsigned wait = POLL; wait < END; wait++) {
        uint64_t count = 1;
        char byte = '!';
        if (!child) {
            tell(out);
            await_store(shared, wait);
            if (wait == EVENT) CHECK(write(event, &count, sizeof count) == sizeof count);
            else if (wait == PIPE) tell(out);
            else CHECK(send(sockets[0], &byte, 1, 0) == 1);
            hear(in);
            continue;
        }
        hear(in);
        shared->before_sleep = wait;
        if (wait == POLL) {
            struct pollfd ready = { .fd = sockets[1], .events = POLLIN };
            CHECK(poll(&ready, 1, 10000) == 1 && ready.revents == POLLIN);
        } else if (wait == EPOLL) {
            struct epoll_event ready;
            CHECK(epoll_wait(epoll, &ready, 1, 10000) == 1 && ready.events == EPOLLIN);
        }
        if (wait == EVENT) CHECK(read(event, &count, sizeof count) == sizeof count && count == 1);
        else if (wait == PIPE) hear(in);
        else CHECK(recv(sockets[1], &byte, 1, 0) == 1 && byte == '!');
        tell(out);
    }
    if (child) CHECK(close(epoll) == 0);
}

static void raise_counters(struct shared *shared, int file)
{
    for (int i = 0; i < RAISES; i++) {
        CHECK(flock(file, LOCK_EX) == 0);
        shared->flock_counter++;
        CHECK(flock(file, LOCK_UN) == 0);
        struct flock lock = { .l_type = F_WRLCK, .l_whence = SEEK_SET, .l_start = 0, .l_len = 1 };
        CHECK(fcntl(file, F_SETLKW, &lock) == 0);
        shared->fcntl_counter++;
        lock.l_type = F_UNLCK;
        CHECK(fcntl(file, F_SETLK, &lock) == 0);
    }
}

static void run(struct shared *shared, unsigned char *tail)
{
    int out = child ? to_parent[1] : to_child[1], in = child ? to_child[0] : to_parent[0];
    for (unsigned round = 1; round <= ROUNDS; round++) {
        if (!child) {
            for (int i = 0; i < 256; i++) shared->request[i] = round * 1000 + i;
            tell(out);
            hear(in);
            for (int i = 0; i < 256; i++) CHECK(shared->reply[i] == round * 1000 + 2 * i);
        } else {
            hear(in);
            for (int i = 0; i < 256; i++) CHECK(shared->request[i] == round * 1000 + i);
            for (int i = 0; i < 256; i++) shared->reply[i] = shared->request[i] + i;
            tell(out);
        }
    }

    /* A new description, so flock() excludes the other process. */
    int file = open("/tmp/shared-lock", O_CREAT | O_RDWR, 0600);
    CHECK(file >= 0);
    tell(out);
    hear(in);
    raise_counters(shared, file);
    tell(out);
    hear(in);
    CHECK(shared->flock_counter == 2 * RAISES);
    CHECK(shared->fcntl_counter == 2 * RAISES);
    CHECK(close(file) == 0);

    /* Both sides store to one page before either hears of the other. */
    for (int round = 1; round <= 50; round++) {
        for (int i = 0; i < 256; i++) shared->slots[child][i] = round + child * 100;
        tell(out);
        hear(in);
        for (int i = 0; i < 256; i++) CHECK(shared->slots[!child][i] == round + !child * 100);
        tell(out);
        hear(in);
    }

    /* A sleep publishes what was stored before it when it begins, not when it
       ends: the parent sees the store long before the child's sleep is over. */
    if (!child) {
        await_store(shared, 99);
        hear(in);
    } else {
        shared->before_sleep = 99;
        CHECK(nanosleep(&(struct timespec){ .tv_sec = 3 }, NULL) == 0);
        tell(out);
    }
    stores_before_waits(shared, out, in);

    /* The kernel's own store into the region reaches the other side. */
    if (!child) {
        int source = open("/tmp/shared-source", O_CREAT | O_RDWR | O_TRUNC, 0600);
        CHECK(source >= 0 && write(source, "read into shared memory", 24) == 24);
        CHECK(lseek(source, 0, SEEK_SET) == 0 && read(source, shared->file, 24) == 24);
        CHECK(close(source) == 0);
        tell(out);
        hear(in);
    } else {
        hear(in);
        CHECK(strcmp(shared->file, "read into shared memory") == 0);
        tell(out);
    }

    /* The last page of the region outlives the middle, and moves. */
    CHECK(munmap(tail - PAGE, PAGE) == 0);
    if (child) {
        unsigned char *moved = mremap(tail, PAGE, 2 * PAGE, MREMAP_MAYMOVE);
        CHECK(moved != MAP_FAILED);
        tail = moved;
    }
    for (int round = 1; round <= 20; round++) {
        if (!child) { tail[7] = round; tell(out); hear(in); CHECK(tail[9] == round + 1); }
        else { hear(in); CHECK(tail[7] == round); tail[9] = round + 1; tell(out); }
    }
}

int main(void)
{
    struct shared *shared = mmap(NULL, 3 * PAGE, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
    CHECK(shared != MAP_FAILED && pipe(to_child) == 0 && pipe(to_parent) == 0);
    CHECK(socketpair(AF_UNIX, SOCK_STREAM, 0, sockets) == 0 && (event = eventfd(0, 0)) >= 0);
    unsigned char *tail = (unsigned char *)shared + 2 * PAGE;
    shared->request[0] = 77;
    pid_t pid = fork();
    CHECK(pid >= 0);
    if (pid == 0) {
        child = 1;
        CHECK(shared->request[0] == 77);
        run(shared, tail);
        /* A store no call announces is published when the process ends. */
        shared->reply[0] = 4242;
        _exit(0);
    }
    run(shared, tail);
    int status;
    CHECK(waitpid(pid, &status, 0) == pid && WIFEXITED(status) && WEXITSTATUS(status) == 0);
    CHECK(shared->reply[0] == 4242);
    printf("ok\n");
    return 0;
}
