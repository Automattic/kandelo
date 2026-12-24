/*
 * What the end of a socket timeout must and must not do. Used by
 * host/test/socket-timeout.test.ts.
 *
 * "accept": a listener's SO_RCVTIMEO ends accept, with EAGAIN.
 *
 * "replay": a send that SO_SNDTIMEO ended is over: nothing may run it, or a
 * later call of the same thread, again. The kernel Worker once kept the timed-out
 * sender in its list of waiting writers, and the next general wake-up ran
 * whatever call that thread was making by then: a repeated clone started two
 * threads on one stack. The program lets a send of each form time out, then creates threads while
 * another thread sends ignored signals, each of which is such a wake-up, and
 * counts the threads that start.
 *
 * WHY C: the test exercises these calls as C programs make them, through
 * musl and its syscall glue.
 */
#define _GNU_SOURCE
#include <errno.h>
#include <netinet/in.h>
#include <pthread.h>
#include <signal.h>
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/time.h>
#include <sys/uio.h>
#include <time.h>
#include <unistd.h>

#define CHECK(cond)                                                         \
    do {                                                                    \
        if (!(cond)) {                                                      \
            fprintf(stderr, "FAIL line %d: %s (errno %d)\n", __LINE__, #cond, errno); \
            _exit(1);                                                       \
        }                                                                   \
    } while (0)

enum { THREADS = 60 };

static int started, done;

static void *count(void *arg)
{
    (void)arg;
    __atomic_add_fetch(&started, 1, __ATOMIC_SEQ_CST);
    return NULL;
}

static void *disturb(void *arg)
{
    (void)arg;
    while (!__atomic_load_n(&done, __ATOMIC_SEQ_CST)) CHECK(kill(getpid(), SIGURG) == 0);
    return NULL;
}

static double now_ms(void)
{
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec * 1e3 + t.tv_nsec / 1e6;
}

static void accept_times_out(void)
{
    struct sockaddr_in name = { .sin_family = AF_INET, .sin_addr.s_addr = htonl(INADDR_LOOPBACK) };
    struct timeval limit = { 0, 100 * 1000 };
    int listener = socket(AF_INET, SOCK_STREAM, 0);
    CHECK(listener >= 0 && bind(listener, (struct sockaddr *)&name, sizeof name) == 0 && listen(listener, 1) == 0);
    CHECK(setsockopt(listener, SOL_SOCKET, SO_RCVTIMEO, &limit, sizeof limit) == 0);
    for (int i = 0; i < 3; i++) {
        double start = now_ms();
        CHECK((i ? accept4(listener, NULL, NULL, SOCK_CLOEXEC) : accept(listener, NULL, NULL)) == -1 && errno == EAGAIN);
        CHECK(now_ms() - start >= 99);
    }
    CHECK(close(listener) == 0);
}

static void replay(void)
{
    static char block[1 << 16];
    int fds[2];
    pthread_t disturber, thread;
    struct timeval limit = { 0, 30 * 1000 };
    struct iovec iov = { block, 2 };
    struct msghdr msg = { .msg_iov = &iov, .msg_iovlen = 1 };
    CHECK(signal(SIGURG, SIG_IGN) != SIG_ERR);
    CHECK(socketpair(AF_UNIX, SOCK_STREAM, 0, fds) == 0);
    CHECK(setsockopt(fds[0], SOL_SOCKET, SO_SNDTIMEO, &limit, sizeof limit) == 0);
    while (send(fds[0], block, sizeof block, MSG_DONTWAIT) > 0) {}
    CHECK(errno == EAGAIN);
    CHECK(write(fds[0], block, 2) == -1 && errno == EAGAIN);
    CHECK(send(fds[0], block, 2, 0) == -1 && errno == EAGAIN);
    CHECK(writev(fds[0], &iov, 1) == -1 && errno == EAGAIN);
    CHECK(sendmsg(fds[0], &msg, 0) == -1 && errno == EAGAIN);
    CHECK(pthread_create(&disturber, NULL, disturb, NULL) == 0);
    for (int i = 0; i < THREADS; i++) {
        CHECK(sendmsg(fds[0], &msg, 0) == -1 && errno == EAGAIN);
        CHECK(pthread_create(&thread, NULL, count, NULL) == 0);
        CHECK(pthread_join(thread, NULL) == 0);
        if (__atomic_load_n(&started, __ATOMIC_SEQ_CST) != i + 1) {
            fprintf(stderr, "%d threads started for %d created\n", started, i + 1);
            _exit(1);
        }
    }
    __atomic_store_n(&done, 1, __ATOMIC_SEQ_CST);
    CHECK(pthread_join(disturber, NULL) == 0);
}

int main(int argc, char **argv)
{
    CHECK(argc == 2);
    if (strcmp(argv[1], "accept") == 0) accept_times_out();
    else replay();
    printf("ok\n");
    return 0;
}
