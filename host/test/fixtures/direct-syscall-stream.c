/*
 * Data transfer on connected stream sockets through the in-thread kernel
 * (docs/in-thread-kernel.md). argv[2] picks the sockets: "unix" (default) or
 * "tcp", a connection to a listener in the same computer. argv[1] picks how
 * the second process of each exchange makes its calls:
 *
 * - "direct" (default): in its own Worker, like the first;
 * - "mixed": on the channel. The child attaches a System V segment, which
 *   keeps every later call of that process on the channel, while its
 *   parent stays on the direct path. Every wakeup between the two then
 *   crosses paths, in both directions.
 *
 * An exchange is lockstep: neither side sends until it has received, so one
 * lost wakeup leaves both asleep forever and the test times out. No check
 * depends on how long a wait took, except the socket timeout itself.
 *
 * Prints "ok" when every check passes.
 *
 * WHY C: the test exercises the socket calls as C programs make them,
 * through musl and its syscall glue.
 */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <netinet/in.h>
#include <pthread.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/ipc.h>
#include <sys/shm.h>
#include <sys/socket.h>
#include <sys/uio.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define CHECK(cond)                                                         \
    do {                                                                    \
        if (!(cond)) {                                                      \
            fprintf(stderr, "FAIL line %d: %s (errno %d)\n", __LINE__, #cond, errno); \
            _exit(1);                                                       \
        }                                                                   \
    } while (0)

enum { ROUNDS = 1000, BULK = 1 << 20 };

static int mixed, tcp;

static void pair(int fds[2])
{
    if (!tcp) {
        CHECK(socketpair(AF_UNIX, SOCK_STREAM, 0, fds) == 0);
        return;
    }
    struct sockaddr_in name = { .sin_family = AF_INET, .sin_addr.s_addr = htonl(INADDR_LOOPBACK) };
    socklen_t len = sizeof name;
    int listener = socket(AF_INET, SOCK_STREAM, 0);
    CHECK(listener >= 0 && bind(listener, (struct sockaddr *)&name, len) == 0 && listen(listener, 1) == 0);
    CHECK(getsockname(listener, (struct sockaddr *)&name, &len) == 0);
    CHECK((fds[0] = socket(AF_INET, SOCK_STREAM, 0)) >= 0);
    CHECK(connect(fds[0], (struct sockaddr *)&name, sizeof name) == 0);
    CHECK((fds[1] = accept(listener, NULL, NULL)) >= 0);
    CHECK(close(listener) == 0);
}

static void sleep_ms(long ms)
{
    struct timespec t = { ms / 1000, (ms % 1000) * 1000000L };
    while (nanosleep(&t, &t) != 0 && errno == EINTR) {}
}

static double now_ms(void)
{
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec * 1e3 + t.tv_nsec / 1e6;
}

/* Send `len` bytes with call number `how`. */
static ssize_t put(int fd, const void *buf, size_t len, int how)
{
    struct iovec iov[2] = {
        { (void *)buf, len / 2 }, { (char *)buf + len / 2, len - len / 2 },
    };
    struct msghdr msg = { .msg_iov = iov, .msg_iovlen = 2 };
    switch (how % 5) {
    case 0: return write(fd, buf, len);
    case 1: return send(fd, buf, len, 0);
    case 2: return sendto(fd, buf, len, MSG_NOSIGNAL, NULL, 0);
    case 3: return writev(fd, iov, 2);
    default: return sendmsg(fd, &msg, 0);
    }
}

/* Receive up to `len` bytes with call number `how`. The recvmsg form offers
 * a control buffer, as programs that may be passed descriptors do. */
static ssize_t get(int fd, void *buf, size_t len, int how)
{
    char control[CMSG_SPACE(sizeof(int))];
    struct iovec iov[2] = {
        { buf, len / 2 }, { (char *)buf + len / 2, len - len / 2 },
    };
    struct msghdr msg = {
        .msg_iov = iov, .msg_iovlen = 2,
        .msg_control = control, .msg_controllen = sizeof control,
    };
    switch (how % 5) {
    case 0: return read(fd, buf, len);
    case 1: return recv(fd, buf, len, 0);
    case 2: return recvfrom(fd, buf, len, 0, NULL, NULL);
    case 3: return readv(fd, iov, 2);
    default: return recvmsg(fd, &msg, 0);
    }
}

static pid_t start_peer(void)
{
    pid_t pid = fork();
    CHECK(pid >= 0);
    if (pid == 0 && mixed) {
        int segment = shmget(IPC_PRIVATE, 4096, IPC_CREAT | 0600);
        CHECK(segment >= 0 && shmat(segment, NULL, 0) != (void *)-1);
        CHECK(shmctl(segment, IPC_RMID, NULL) == 0);
    }
    return pid;
}

static void reap(pid_t pid)
{
    int status;
    CHECK(waitpid(pid, &status, 0) == pid);
    CHECK(WIFEXITED(status) && WEXITSTATUS(status) == 0);
}

/* Lockstep echo with another process; every call form on both sides. */
static void lockstep(void)
{
    int fds[2];
    pair(fds);
    pid_t pid = start_peer();
    int fd = fds[pid == 0];
    CHECK(close(fds[pid != 0]) == 0);
    uint32_t value;
    for (uint32_t i = 0; i < ROUNDS; i++) {
        if (pid != 0) CHECK(put(fd, &i, sizeof i, i) == sizeof i);
        CHECK(get(fd, &value, sizeof value, i / 5) == sizeof value);
        CHECK(value == i);
        if (pid == 0) CHECK(put(fd, &i, sizeof i, i / 7) == sizeof i);
    }
    if (pid == 0) _exit(0);
    reap(pid);
    /* The peer is gone: end of file, then EPIPE with SIGPIPE suppressed. A
     * TCP sender learns of it only from a reset (reset_while_asleep). */
    CHECK(recv(fd, &value, sizeof value, 0) == 0);
    if (!tcp) CHECK(send(fd, &value, sizeof value, MSG_NOSIGNAL) == -1 && errno == EPIPE);
    CHECK(close(fd) == 0);
}

/* One byte stream larger than the socket buffer: the sender sleeps on a full
 * buffer and the receiver on an empty one. */
static void bulk(int child_sends)
{
    static unsigned char out[40000], in[50000];
    int fds[2];
    pair(fds);
    pid_t pid = start_peer();
    int fd = fds[pid == 0];
    CHECK(close(fds[pid != 0]) == 0);
    if ((pid == 0) == child_sends) {
        size_t sent = 0;
        for (int how = 0; sent < BULK; how++) {
            size_t want = BULK - sent < sizeof out ? BULK - sent : sizeof out;
            for (size_t i = 0; i < want; i++) out[i] = (unsigned char)((sent + i) * 31 >> 3);
            ssize_t n = put(fd, out, want, how);
            CHECK(n > 0);
            sent += n;
        }
    } else {
        size_t received = 0;
        for (int how = 0; received < BULK; how++) {
            ssize_t n = get(fd, in, 1 + (how * 7919) % sizeof in, how);
            CHECK(n > 0);
            for (ssize_t i = 0; i < n; i++) CHECK(in[i] == (unsigned char)((received + i) * 31 >> 3));
            received += n;
        }
    }
    if (pid == 0) _exit(0);
    reap(pid);
    CHECK(close(fd) == 0);
}

static void flags(void)
{
    int fds[2];
    char buf[16] = "";
    pair(fds);
    CHECK(recv(fds[0], buf, 1, MSG_DONTWAIT) == -1 && errno == EAGAIN);
    CHECK(fcntl(fds[0], F_SETFL, O_NONBLOCK) == 0);
    CHECK(read(fds[0], buf, 1) == -1 && errno == EAGAIN);
    CHECK(fcntl(fds[0], F_SETFL, 0) == 0);
    CHECK(send(fds[1], "abcdef", 6, 0) == 6);
    CHECK(recv(fds[0], buf, 3, MSG_PEEK) == 3 && memcmp(buf, "abc", 3) == 0);
    CHECK(recv(fds[0], buf, 6, MSG_WAITALL) == 6 && memcmp(buf, "abcdef", 6) == 0);
    CHECK(send(fds[1], buf, 0, 0) == 0);
    CHECK(recv(fds[0], buf, 0, 0) == 0);
    /* An address on a stream socket, and a bad buffer. */
    struct sockaddr_storage from;
    socklen_t fromlen = sizeof from;
    CHECK(send(fds[1], "g", 1, 0) == 1);
    CHECK(recvfrom(fds[0], buf, 1, 0, (struct sockaddr *)&from, &fromlen) == 1 && buf[0] == 'g');
    CHECK(send(fds[1], (void *)0xfffffff0u, 8, 0) == -1 && errno == EFAULT);
    CHECK(recv(fds[0], buf, 1, MSG_DONTWAIT) == -1 && errno == EAGAIN);
    CHECK(close(fds[0]) == 0 && close(fds[1]) == 0);
}

/* ---- One thread asleep in a receive, and what ends it. ---- */

struct sleeper {
    pthread_t thread;
    int fd, ready[2], how;
    ssize_t n;
    int error;
    double took;
    char buf[8];
};

static void *sleep_in_get(void *arg)
{
    struct sleeper *s = arg;
    CHECK(write(s->ready[1], "r", 1) == 1);
    s->n = get(s->fd, s->buf, sizeof s->buf, s->how);
    s->error = errno;
    return NULL;
}

static void begin_sleep(struct sleeper *s, int fd, int how)
{
    char c;
    memset(s, 0, sizeof *s);
    s->fd = fd;
    s->how = how;
    CHECK(pipe(s->ready) == 0);
    CHECK(pthread_create(&s->thread, NULL, sleep_in_get, s) == 0);
    CHECK(read(s->ready[0], &c, 1) == 1);
    sleep_ms(30); /* let it enter the call; either order must work */
}

static void end_sleep(struct sleeper *s)
{
    CHECK(pthread_join(s->thread, NULL) == 0);
    CHECK(close(s->ready[0]) == 0 && close(s->ready[1]) == 0);
}

static volatile sig_atomic_t handled;
static void on_signal(int sig) { (void)sig; handled++; }

static void catch(int sig, int flags)
{
    struct sigaction action = { .sa_handler = on_signal, .sa_flags = flags };
    CHECK(sigaction(sig, &action, NULL) == 0);
    handled = 0;
}

static void signals(void)
{
    struct sleeper s;
    int fds[2];
    pair(fds);
    for (int how = 0; how < 5; how++) {
        catch(SIGUSR1, 0);
        begin_sleep(&s, fds[0], how);
        CHECK(pthread_kill(s.thread, SIGUSR1) == 0);
        end_sleep(&s);
        CHECK(s.n == -1 && s.error == EINTR && handled == 1);

        catch(SIGUSR1, SA_RESTART);
        begin_sleep(&s, fds[0], how);
        CHECK(pthread_kill(s.thread, SIGUSR1) == 0);
        while (!handled) sleep_ms(1);
        CHECK(put(fds[1], "again", 5, how) == 5);
        end_sleep(&s);
        CHECK(s.n == 5 && memcmp(s.buf, "again", 5) == 0 && handled == 1);
    }
    /* A caught SIGPIPE reaches its handler before send returns. */
    struct linger none = { 1, 0 };
    char c;
    if (tcp) CHECK(setsockopt(fds[0], SOL_SOCKET, SO_LINGER, &none, sizeof none) == 0);
    CHECK(close(fds[0]) == 0);
    if (tcp) CHECK(recv(fds[1], &c, 1, 0) == -1 && errno == ECONNRESET);
    catch(SIGPIPE, 0);
    CHECK(send(fds[1], "x", 1, 0) == -1 && errno == EPIPE && handled == 1);
    CHECK(close(fds[1]) == 0);
}

/* A child tells its parent that its thread is asleep. Starting the child and
 * the thread's Worker can take longer than any wait the parent would guess. */
static void tell_asleep(const int asleep[2])
{
    CHECK(write(asleep[1], "a", 1) == 1);
}

static void wait_until_asleep(const int asleep[2])
{
    char c;
    CHECK(close(asleep[1]) == 0); /* a child that fails reads as the end */
    CHECK(read(asleep[0], &c, 1) == 1);
    CHECK(close(asleep[0]) == 0);
}

/* A default action ends a process whose thread is asleep in a receive. */
static void killed_while_asleep(void)
{
    int fds[2], status, asleep[2];
    pair(fds);
    CHECK(pipe(asleep) == 0);
    pid_t pid = fork();
    CHECK(pid >= 0);
    if (pid == 0) {
        struct sleeper s;
        begin_sleep(&s, fds[0], 1);
        tell_asleep(asleep);
        end_sleep(&s);
        _exit(3);
    }
    wait_until_asleep(asleep);
    CHECK(kill(pid, SIGTERM) == 0);
    CHECK(waitpid(pid, &status, 0) == pid && WIFSIGNALED(status) && WTERMSIG(status) == SIGTERM);
    CHECK(close(fds[0]) == 0 && close(fds[1]) == 0);
}

static void limit(int fd, int option, long ms)
{
    struct timeval time = { ms / 1000, ms % 1000 * 1000 };
    CHECK(setsockopt(fd, SOL_SOCKET, option, &time, sizeof time) == 0);
}

static void *wait_out(void *arg)
{
    struct sleeper *s = arg;
    double start = now_ms();
    sleep_in_get(s);
    s->took = now_ms() - start;
    return NULL;
}

/* SO_RCVTIMEO and SO_SNDTIMEO. */
static void timeout(void)
{
    static char block[1 << 16];
    struct sleeper s;
    int fds[2], status;
    char c;
    pair(fds);
    limit(fds[0], SO_RCVTIMEO, 100);
    double start = now_ms();
    CHECK(recv(fds[0], &c, 1, 0) == -1 && errno == EAGAIN);
    CHECK(now_ms() - start >= 99);
    CHECK(send(fds[1], "t", 1, 0) == 1);
    CHECK(recv(fds[0], &c, 1, 0) == 1 && c == 't');

    /* A full socket, for each form of send. */
    limit(fds[0], SO_SNDTIMEO, 60);
    for (int how = 0; how < 5; how++) {
        while (send(fds[0], block, sizeof block, MSG_DONTWAIT) > 0) {}
        CHECK(errno == EAGAIN);
        start = now_ms();
        CHECK(put(fds[0], block, 2, how) == -1 && errno == EAGAIN);
        CHECK(now_ms() - start >= 59);
    }

    /* Data ends the wait early, for each form of receive. */
    limit(fds[0], SO_RCVTIMEO, 60000);
    for (int how = 0; how < 5; how++) {
        begin_sleep(&s, fds[0], how);
        CHECK(put(fds[1], "data", 4, how) == 4);
        end_sleep(&s);
        CHECK(s.n == 4 && memcmp(s.buf, "data", 4) == 0);
    }

    /* Any signal in the computer wakes every sleeper: the wait keeps its
     * deadline, and one ignored does not interrupt it. */
    limit(fds[0], SO_RCVTIMEO, 400);
    CHECK(signal(SIGURG, SIG_IGN) != SIG_ERR);
    memset(&s, 0, sizeof s);
    s.fd = fds[0];
    s.how = 1;
    CHECK(pipe(s.ready) == 0 && pthread_create(&s.thread, NULL, wait_out, &s) == 0);
    CHECK(read(s.ready[0], &c, 1) == 1);
    for (int i = 0; i < 10; i++) {
        CHECK(kill(getpid(), SIGURG) == 0);
        sleep_ms(20);
    }
    end_sleep(&s);
    if (s.took < 399 || s.took >= 800) fprintf(stderr, "waited %.3f ms\n", s.took);
    CHECK(s.n == -1 && s.error == EAGAIN && s.took >= 399 && s.took < 800);

    /* A caught signal ends it even with SA_RESTART: restarted, it would wait
     * its whole timeout again. */
    limit(fds[0], SO_RCVTIMEO, 60000);
    catch(SIGUSR1, SA_RESTART);
    begin_sleep(&s, fds[0], 1);
    CHECK(pthread_kill(s.thread, SIGUSR1) == 0);
    end_sleep(&s);
    CHECK(s.n == -1 && s.error == EINTR && handled == 1);

    /* A process stopped past the timeout reports it once continued. */
    limit(fds[0], SO_RCVTIMEO, 400);
    int asleep[2];
    CHECK(pipe(asleep) == 0);
    pid_t pid = fork();
    CHECK(pid >= 0);
    if (pid == 0) {
        start = now_ms();
        tell_asleep(asleep); /* about to be */
        ssize_t n = recv(fds[0], &c, 1, 0);
        int error = errno;
        double took = now_ms() - start;
        _exit(n == -1 && error == EAGAIN && took >= 599 && took < 950 ? 0 : 3);
    }
    wait_until_asleep(asleep);
    sleep_ms(100);
    CHECK(kill(pid, SIGSTOP) == 0);
    CHECK(waitpid(pid, &status, WUNTRACED) == pid && WIFSTOPPED(status));
    sleep_ms(550);
    CHECK(kill(pid, SIGCONT) == 0);
    reap(pid);
    CHECK(close(fds[0]) == 0 && close(fds[1]) == 0);

    /* A listener's receive timeout bounds accept. */
    struct sockaddr_in name = { .sin_family = AF_INET, .sin_addr.s_addr = htonl(INADDR_LOOPBACK) };
    int listener = socket(AF_INET, SOCK_STREAM, 0);
    CHECK(listener >= 0 && bind(listener, (struct sockaddr *)&name, sizeof name) == 0 && listen(listener, 1) == 0);
    limit(listener, SO_RCVTIMEO, 100);
    start = now_ms();
    CHECK(accept(listener, NULL, NULL) == -1 && errno == EAGAIN);
    CHECK(now_ms() - start >= 99 && close(listener) == 0);
}

static void cancel(void)
{
    struct sleeper s;
    void *result;
    int fds[2];
    pair(fds);
    begin_sleep(&s, fds[0], 1);
    CHECK(pthread_cancel(s.thread) == 0);
    CHECK(pthread_join(s.thread, &result) == 0 && result == PTHREAD_CANCELED);
    CHECK(close(s.ready[0]) == 0 && close(s.ready[1]) == 0);
    CHECK(close(fds[0]) == 0 && close(fds[1]) == 0);
}

/* Another thread closes the descriptor and reuses its number: the call that
 * was already waiting keeps the socket it named. */
static void closed_while_asleep(int use_pipe)
{
    struct sleeper s;
    int mine[2], other[2];
    char c;
    for (int how = 0; how < 5; how++) {
        if (use_pipe && how != 0 && how != 3) continue; /* read and readv */
        if (use_pipe) CHECK(pipe(mine) == 0);
        else pair(mine);
        pair(other);
        CHECK(write(other[1], "wrong", 5) == 5);
        begin_sleep(&s, mine[0], how);
        CHECK(dup2(other[0], mine[0]) == mine[0]);
        CHECK(put(mine[1], "mine", 4, use_pipe ? 0 : how) == 4);
        end_sleep(&s);
        CHECK(s.n == 4 && memcmp(s.buf, "mine", 4) == 0);
        CHECK(read(mine[0], &c, 1) == 1 && c == 'w');
        CHECK(close(mine[0]) == 0 && close(mine[1]) == 0);
        CHECK(close(other[0]) == 0 && close(other[1]) == 0);
    }
}

static void ended_while_asleep(void)
{
    struct sleeper s;
    int fds[2];
    /* The peer's last close, then this side's own SHUT_RD. */
    for (int own = 0; own < 2; own++) {
        pair(fds);
        begin_sleep(&s, fds[0], 4);
        CHECK((own ? shutdown(fds[0], SHUT_RD) : close(fds[1])) == 0);
        end_sleep(&s);
        CHECK(s.n == 0);
        CHECK(close(fds[0]) == 0);
        if (own) CHECK(close(fds[1]) == 0);
    }
}

/* A TCP peer that closes with no linger time resets the connection: the
 * receiver asleep in this process learns of it as an error. */
static void reset_while_asleep(void)
{
    struct sleeper s;
    struct linger none = { 1, 0 };
    int fds[2];
    for (int how = 0; how < 5; how++) {
        pair(fds);
        begin_sleep(&s, fds[how & 1], how);
        CHECK(setsockopt(fds[~how & 1], SOL_SOCKET, SO_LINGER, &none, sizeof none) == 0);
        CHECK(close(fds[~how & 1]) == 0);
        end_sleep(&s);
        CHECK(s.n == -1 && s.error == ECONNRESET);
        CHECK(send(fds[how & 1], "x", 1, MSG_NOSIGNAL) == -1 && errno == EPIPE);
        CHECK(close(fds[how & 1]) == 0);
    }
}

/* ---- Descriptors in flight. ---- */

static void pass(int fd, int passed, const char *data, size_t len)
{
    union { struct cmsghdr align; char bytes[CMSG_SPACE(sizeof(int))]; } control;
    struct iovec iov = { (void *)data, len };
    struct msghdr msg = {
        .msg_iov = &iov, .msg_iovlen = 1,
        .msg_control = &control, .msg_controllen = sizeof control,
    };
    memset(&control, 0, sizeof control);
    struct cmsghdr *c = CMSG_FIRSTHDR(&msg);
    c->cmsg_level = SOL_SOCKET;
    c->cmsg_type = SCM_RIGHTS;
    c->cmsg_len = CMSG_LEN(sizeof(int));
    memcpy(CMSG_DATA(c), &passed, sizeof passed);
    CHECK(sendmsg(fd, &msg, 0) == (ssize_t)len);
}

static int take(int fd, char *buf, size_t len, ssize_t *n)
{
    union { struct cmsghdr align; char bytes[CMSG_SPACE(sizeof(int))]; } control;
    struct iovec iov = { buf, len };
    struct msghdr msg = {
        .msg_iov = &iov, .msg_iovlen = 1,
        .msg_control = &control, .msg_controllen = sizeof control,
    };
    int received = -1;
    *n = recvmsg(fd, &msg, 0);
    for (struct cmsghdr *c = CMSG_FIRSTHDR(&msg); *n >= 0 && c; c = CMSG_NXTHDR(&msg, c))
        if (c->cmsg_level == SOL_SOCKET && c->cmsg_type == SCM_RIGHTS)
            memcpy(&received, CMSG_DATA(c), sizeof received);
    return received;
}

static int taker_fd, taken;
static ssize_t taken_len;
static char taken_data[8];
static void *take_one(void *arg)
{
    CHECK(write(*(int *)arg, "r", 1) == 1);
    taken = take(taker_fd, taken_data, sizeof taken_data, &taken_len);
    return NULL;
}

static void rights(void)
{
    int fds[2], carried[2], ready[2];
    char buf[8];
    ssize_t n;
    pthread_t thread;
    /* A receiver asleep in-thread is woken by a message with a descriptor. */
    pair(fds);
    CHECK(pipe(carried) == 0 && pipe(ready) == 0);
    taker_fd = fds[0];
    CHECK(pthread_create(&thread, NULL, take_one, &ready[1]) == 0);
    CHECK(read(ready[0], buf, 1) == 1);
    sleep_ms(30);
    pass(fds[1], carried[0], "fd", 2);
    CHECK(pthread_join(thread, NULL) == 0);
    CHECK(taken_len == 2 && taken >= 0 && memcmp(taken_data, "fd", 2) == 0);
    CHECK(write(carried[1], "z", 1) == 1);
    CHECK(read(taken, buf, 1) == 1 && buf[0] == 'z');
    CHECK(close(taken) == 0);

    /* Plain bytes around a descriptor arrive in order, and the descriptor
     * with its own message only. */
    CHECK(send(fds[1], "a", 1, 0) == 1);
    pass(fds[1], carried[0], "b", 1);
    CHECK(send(fds[1], "c", 1, 0) == 1);
    CHECK(take(fds[0], buf, 1, &n) == -1 && n == 1 && buf[0] == 'a');
    int received = take(fds[0], buf, 1, &n);
    CHECK(received >= 0 && n == 1 && buf[0] == 'b');
    CHECK(close(received) == 0);
    CHECK(take(fds[0], buf, 1, &n) == -1 && n == 1 && buf[0] == 'c');

    /* read(2) cannot return the descriptor, so it is discarded: once this
     * process closes its own copy, the pipe has no reader. */
    pass(fds[1], carried[0], "d", 1);
    CHECK(close(carried[0]) == 0);
    CHECK(write(carried[1], "z", 1) == 1);
    CHECK(read(fds[0], buf, sizeof buf) == 1 && buf[0] == 'd');
    catch(SIGPIPE, 0);
    CHECK(write(carried[1], "z", 1) == -1 && errno == EPIPE && handled == 1);
    CHECK(close(carried[1]) == 0);

    /* So does the last close of a socket that still holds one. */
    CHECK(pipe(carried) == 0);
    pass(fds[1], carried[0], "e", 1);
    CHECK(close(carried[0]) == 0);
    CHECK(close(fds[0]) == 0);
    CHECK(write(carried[1], "z", 1) == -1 && errno == EPIPE && handled == 2);
    CHECK(close(carried[1]) == 0 && close(fds[1]) == 0);
    CHECK(close(ready[0]) == 0 && close(ready[1]) == 0);
}

int main(int argc, char **argv)
{
    mixed = argc > 1 && strcmp(argv[1], "mixed") == 0;
    tcp = argc > 2 && strcmp(argv[2], "tcp") == 0;
    lockstep();
    bulk(0);
    bulk(1);
    flags();
    signals();
    killed_while_asleep();
    timeout();
    cancel();
    closed_while_asleep(0);
    closed_while_asleep(1);
    ended_while_asleep();
    if (tcp) reset_while_asleep();
    else rights();
    printf("ok\n");
    return 0;
}
