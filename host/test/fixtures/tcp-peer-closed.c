/*
 * What one end of a TCP connection within the computer sees after the other
 * end closed. The closed end can read nothing more, so bytes sent to it are
 * answered with a reset; a half close, and a descriptor still open elsewhere,
 * are not.
 *
 * argv[1] picks one group of checks ("all" runs every one). Prints "ok" when
 * all pass.
 *
 * It also builds and passes on macOS, which is its reference:
 *     cc -o /tmp/tcp-peer-closed tcp-peer-closed.c && /tmp/tcp-peer-closed all
 * `native` marks what macOS does otherwise and why Kandelo differs.
 *
 * WHY C: the test exercises the socket calls as C programs make them,
 * through libc and its syscall glue.
 */
#define _GNU_SOURCE
#define _DARWIN_C_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <netinet/in.h>
#include <poll.h>
#include <pthread.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/select.h>
#include <sys/socket.h>
#include <sys/uio.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>
#ifdef __APPLE__
enum { native = 1 };
#else
#include <sys/epoll.h>
enum { native = 0 };
#endif

#define CHECK(cond)                                                         \
    do {                                                                    \
        if (!(cond)) {                                                      \
            fprintf(stderr, "FAIL line %d: %s (errno %d)\n", __LINE__, #cond, errno); \
            _exit(1);                                                       \
        }                                                                   \
    } while (0)
/* `call` fails with `error`. */
#define FAILS(call, error) CHECK((errno = 0, (call) == -1) && errno == (error))

static volatile sig_atomic_t sigpipes;
static void on_sigpipe(int sig) { (void)sig; sigpipes++; }

static void sleep_ms(long ms)
{
    struct timespec t = { ms / 1000, (ms % 1000) * 1000000L };
    while (nanosleep(&t, &t) != 0 && errno == EINTR) {}
}

/* A FIN or reset takes a moment to cross a real loopback interface. In
 * Kandelo it has arrived when the call that sent it returns. */
static void arrive(void) { if (native) sleep_ms(30); }

/* A connection: fds[0] made it, fds[1] accepted it. */
static void connection(int fds[2])
{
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

/* The same, with either end as the one that closes. */
static void connection_from(int fds[2], int accepted_closes)
{
    int made[2];
    connection(made);
    fds[0] = made[!accepted_closes];
    fds[1] = made[accepted_closes];
}

static void close_peer(int fd)
{
    CHECK(close(fd) == 0);
    arrive();
}

static int socket_error(int fd)
{
    int error = -1;
    socklen_t len = sizeof error;
    CHECK(getsockopt(fd, SOL_SOCKET, SO_ERROR, &error, &len) == 0);
    return error;
}

/* Send four bytes with call number `how`. */
enum { WAYS = 6 };
static ssize_t send_by(int fd, int how)
{
    struct iovec iov[2] = { { "ab", 2 }, { "cd", 2 } };
    struct msghdr msg = { .msg_iov = iov, .msg_iovlen = 2 };
    ssize_t n;
    switch (how) {
    case 0: n = write(fd, "abcd", 4); break;
    case 1: n = send(fd, "abcd", 4, 0); break;
    case 2: n = sendto(fd, "abcd", 4, 0, NULL, 0); break;
    case 3: n = writev(fd, iov, 2); break;
    case 4: n = sendmsg(fd, &msg, 0); break;
    default: n = send(fd, "abcd", 4, MSG_OOB); break;
    }
    int error = errno;
    arrive();
    errno = error;
    return n;
}

static short polled(int fd, short events)
{
    struct pollfd p = { .fd = fd, .events = events };
    CHECK(poll(&p, 1, 0) >= 0);
    return p.revents;
}

/* The sets of select, asked for alone, that report `fd` ready: 1 for
 * reading, 2 for writing. */
static int selected(int fd)
{
    int ready = 0;
    for (int set = 0; set < 2; set++) {
        fd_set fds;
        struct timeval none = { 0, 0 };
        FD_ZERO(&fds);
        FD_SET(fd, &fds);
        int n = select(fd + 1, set ? NULL : &fds, set ? &fds : NULL, NULL, &none);
        CHECK(n >= 0 && n == !!FD_ISSET(fd, &fds));
        ready |= n << set;
    }
    return ready;
}

/* ---- Sending to a closed peer. ---- */

/* The first send succeeds, later ones fail with EPIPE and SIGPIPE, and the
 * reset is reported once. */
static void sends(void)
{
    char c;
    int fds[2];
    for (int how = 0; how < WAYS * 2; how++) {
        connection_from(fds, how & 1);
        close_peer(fds[1]);
        CHECK(recv(fds[0], &c, 1, 0) == 0);
        CHECK(socket_error(fds[0]) == 0);
        sigpipes = 0;
        CHECK(send_by(fds[0], how / 2) == 4 && sigpipes == 0);
        FAILS(send_by(fds[0], how / 2), EPIPE);
        CHECK(sigpipes == 1);
        FAILS(send(fds[0], "x", 1, MSG_NOSIGNAL), EPIPE);
        CHECK(sigpipes == 1);
        FAILS(recv(fds[0], &c, 1, 0), ECONNRESET);
        CHECK(recv(fds[0], &c, 1, 0) == 0);
        CHECK(socket_error(fds[0]) == 0);
        FAILS(send_by(fds[0], how / 2), EPIPE);
        CHECK(sigpipes == 2);
        CHECK(close(fds[0]) == 0);
    }
    /* Reading SO_ERROR clears it, and the connection stays reset. */
    connection(fds);
    close_peer(fds[1]);
    CHECK(send_by(fds[0], 0) == 4);
    CHECK(socket_error(fds[0]) == ECONNRESET && socket_error(fds[0]) == 0);
    CHECK(recv(fds[0], &c, 1, 0) == 0);
    FAILS(send(fds[0], "x", 1, MSG_NOSIGNAL), EPIPE);
    CHECK(close(fds[0]) == 0);

    /* A send too large for the connection to hold does not wait forever. */
    size_t large = 4 << 20;
    char *bytes = calloc(1, large);
    CHECK(bytes != NULL);
    connection(fds);
    close_peer(fds[1]);
    ssize_t n = send(fds[0], bytes, large, MSG_NOSIGNAL);
    CHECK(n > 0 || (n == -1 && errno == EPIPE));
    arrive();
    FAILS(send(fds[0], "x", 1, MSG_NOSIGNAL), EPIPE);
    CHECK(close(fds[0]) == 0);
    free(bytes);
}

/* Bytes the peer sent before it closed are read before the error. */
static void received(void)
{
    char buf[8];
    int fds[2];
    for (int later_sends = 1; later_sends < 3; later_sends++) {
        connection(fds);
        CHECK(send(fds[1], "reply", 5, 0) == 5);
        close_peer(fds[1]);
        CHECK(send_by(fds[0], 1) == 4);
        if (later_sends == 2) FAILS(send(fds[0], "x", 1, MSG_NOSIGNAL), EPIPE);
        CHECK(polled(fds[0], POLLIN) & POLLIN);
        CHECK(recv(fds[0], buf, 2, 0) == 2 && memcmp(buf, "re", 2) == 0);
        CHECK(recv(fds[0], buf, sizeof buf, MSG_PEEK) == 3);
        CHECK(recv(fds[0], buf, sizeof buf, MSG_WAITALL) == 3 && memcmp(buf, "ply", 3) == 0);
        FAILS(recv(fds[0], buf, sizeof buf, 0), ECONNRESET);
        CHECK(recv(fds[0], buf, sizeof buf, 0) == 0);
        CHECK(close(fds[0]) == 0);
    }
}

/* A close that throws away received bytes resets the connection at once. */
static void unread(void)
{
    char buf[8];
    int fds[2];
    for (int half_closed = 0; half_closed < 2; half_closed++) {
        connection(fds);
        CHECK(send(fds[0], "request", 7, 0) == 7);
        if (half_closed) CHECK(shutdown(fds[0], SHUT_WR) == 0);
        CHECK(send(fds[1], "reply", 5, 0) == 5);
        arrive();
        close_peer(fds[1]);
        if (!native) CHECK(polled(fds[0], 0) == (POLLERR | POLLHUP));
        CHECK(selected(fds[0]) == 3);
        CHECK(recv(fds[0], buf, sizeof buf, 0) == 5 && memcmp(buf, "reply", 5) == 0);
        FAILS(recv(fds[0], buf, sizeof buf, 0), ECONNRESET);
        CHECK(recv(fds[0], buf, sizeof buf, 0) == 0);
        CHECK(socket_error(fds[0]) == 0);
        FAILS(send(fds[0], "x", 1, MSG_NOSIGNAL), EPIPE);
        CHECK(close(fds[0]) == 0);
    }
    connection(fds);
    CHECK(send(fds[0], "request", 7, 0) == 7);
    arrive();
    close_peer(fds[1]);
    CHECK(socket_error(fds[0]) == ECONNRESET && socket_error(fds[0]) == 0);
    CHECK(close(fds[0]) == 0);
    /* A send may report the reset itself, as on Linux; macOS says EPIPE. */
    connection(fds);
    CHECK(send(fds[0], "request", 7, 0) == 7);
    arrive();
    close_peer(fds[1]);
    FAILS(send(fds[0], "x", 1, MSG_NOSIGNAL), native ? EPIPE : ECONNRESET);
    FAILS(send(fds[0], "x", 1, MSG_NOSIGNAL), EPIPE);
    CHECK(close(fds[0]) == 0);
    /* Every byte read: an ordinary end of file. */
    connection(fds);
    CHECK(send(fds[0], "request", 7, 0) == 7);
    CHECK(recv(fds[1], buf, 7, MSG_WAITALL) == 7);
    close_peer(fds[1]);
    CHECK(recv(fds[0], buf, sizeof buf, 0) == 0 && socket_error(fds[0]) == 0);
    CHECK(close(fds[0]) == 0);
}

/* ---- Readiness. ---- */

static void ready(void)
{
    char c;
    int fds[2];
    connection(fds);
    CHECK(polled(fds[0], POLLIN | POLLOUT) == POLLOUT && selected(fds[0]) == 2);
    close_peer(fds[1]);
    /* macOS already reports the hangup here. */
    if (!native) CHECK(polled(fds[0], POLLIN | POLLOUT) == (POLLIN | POLLOUT));
    CHECK(selected(fds[0]) == 3);
#ifndef __APPLE__
    enum { HUNG_UP = EPOLLIN | EPOLLHUP | EPOLLRDHUP };
    struct epoll_event event = { .events = EPOLLIN | EPOLLRDHUP }, edge = { .events = EPOLLIN | EPOLLRDHUP | EPOLLET };
    int level_set = epoll_create1(0), edge_set = epoll_create1(0);
    CHECK(level_set >= 0 && edge_set >= 0);
    CHECK(epoll_ctl(level_set, EPOLL_CTL_ADD, fds[0], &event) == 0);
    CHECK(epoll_ctl(edge_set, EPOLL_CTL_ADD, fds[0], &edge) == 0);
    CHECK(epoll_wait(level_set, &event, 1, 0) == 1 && event.events == (EPOLLIN | EPOLLRDHUP));
    CHECK(epoll_wait(edge_set, &event, 1, 0) == 1 && event.events == (EPOLLIN | EPOLLRDHUP));
    CHECK(epoll_wait(edge_set, &event, 1, 0) == 0);
#endif
    CHECK(send_by(fds[0], 1) == 4);
    /* POLLERR while the error is pending; macOS shows only POLLHUP. */
    if (!native) CHECK(polled(fds[0], POLLIN | POLLOUT) == (POLLIN | POLLERR | POLLHUP));
    if (!native) CHECK(polled(fds[0], 0) == (POLLERR | POLLHUP));
    CHECK(selected(fds[0]) == 3);
#ifndef __APPLE__
    CHECK(epoll_wait(level_set, &event, 1, 0) == 1 && event.events == (HUNG_UP | EPOLLERR));
    CHECK(epoll_wait(edge_set, &event, 1, 0) == 1 && event.events == (HUNG_UP | EPOLLERR));
    CHECK(epoll_wait(edge_set, &event, 1, 0) == 0);
#endif
    FAILS(recv(fds[0], &c, 1, 0), ECONNRESET);
    /* The error is gone and the connection still is: a call on it returns
     * at once, so select reports both directions. */
    CHECK(polled(fds[0], POLLIN | POLLOUT) == (POLLIN | POLLHUP));
    CHECK(selected(fds[0]) == 3);
#ifndef __APPLE__
    CHECK(epoll_wait(level_set, &event, 1, 0) == 1 && event.events == HUNG_UP);
    CHECK(close(level_set) == 0 && close(edge_set) == 0);
#endif
    CHECK(close(fds[0]) == 0);
}

/* ---- A thread already waiting when the reset comes. ---- */

struct waiter {
    pthread_t thread;
    int fd, how;
    volatile int started;
    ssize_t n;
    int error;
    unsigned events;
};

enum { IN_RECV, IN_RECVMSG, IN_POLL_READ, IN_SELECT_READ, IN_SEND, IN_POLL_WRITE, IN_SELECT_WRITE,
    IN_EPOLL_READ, IN_EPOLL_WRITE, IN_POLL_NONE, IN_EPOLL_EDGE };

static void *wait_in_call(void *arg)
{
    struct waiter *w = arg;
    char buf[8];
    struct iovec iov = { buf, sizeof buf };
    struct msghdr msg = { .msg_iov = &iov, .msg_iovlen = 1 };
    static char large[8 << 20];
    short events = w->how == IN_POLL_READ ? POLLIN : w->how == IN_POLL_WRITE ? POLLOUT : 0;
    struct pollfd p = { .fd = w->fd, .events = events };
    fd_set fds;
    FD_ZERO(&fds);
    FD_SET(w->fd, &fds);
    w->started = 1;
    switch (w->how) {
    case IN_RECV: w->n = recv(w->fd, buf, sizeof buf, 0); break;
    case IN_RECVMSG: w->n = recvmsg(w->fd, &msg, 0); break;
    case IN_SEND: w->n = send(w->fd, large, sizeof large, MSG_NOSIGNAL); break;
    case IN_POLL_READ: case IN_POLL_WRITE: case IN_POLL_NONE:
        w->n = poll(&p, 1, -1);
        w->events = (unsigned)p.revents;
        break;
    case IN_SELECT_READ: w->n = select(w->fd + 1, &fds, NULL, NULL, NULL); break;
    case IN_SELECT_WRITE: w->n = select(w->fd + 1, NULL, &fds, NULL, NULL); break;
#ifndef __APPLE__
    default: {
        struct epoll_event event = { .events = w->how == IN_EPOLL_READ ? EPOLLIN
            : w->how == IN_EPOLL_WRITE ? EPOLLOUT : EPOLLIN | EPOLLRDHUP | EPOLLET };
        int set = epoll_create1(0);
        CHECK(set >= 0 && epoll_ctl(set, EPOLL_CTL_ADD, w->fd, &event) == 0);
        if (w->how == IN_EPOLL_EDGE) CHECK(epoll_wait(set, &event, 1, 0) == 1);
        w->n = epoll_wait(set, &event, 1, -1);
        w->events = event.events;
        CHECK(close(set) == 0);
    }
#endif
    }
    w->error = errno;
    return NULL;
}

static void begin_wait(struct waiter *w, int fd, int how)
{
    *w = (struct waiter){ .fd = fd, .how = how };
    CHECK(pthread_create(&w->thread, NULL, wait_in_call, w) == 0);
    while (!w->started) sleep_ms(1);
    sleep_ms(50);
}

static void fill(int fd)
{
    static char bytes[65536];
    int flags = fcntl(fd, F_GETFL);
    CHECK(fcntl(fd, F_SETFL, flags | O_NONBLOCK) == 0);
    for (int full = 0; full < 3;) {
        while (send(fd, bytes, sizeof bytes, 0) > 0) full = 0;
        CHECK(errno == EAGAIN);
        full++;
        arrive();
    }
    CHECK(fcntl(fd, F_SETFL, flags) == 0);
}

static void waiting(void)
{
    struct waiter w;
    char c;
    int fds[2];
    for (int how = 0; how <= IN_EPOLL_WRITE; how++) {
        if (native && how >= IN_EPOLL_READ) continue;
        int writes = how == IN_SEND || how == IN_POLL_WRITE || how == IN_SELECT_WRITE || how == IN_EPOLL_WRITE;
        connection(fds);
        if (writes && how != IN_SEND) fill(fds[0]);
        else if (!writes) CHECK(send(fds[0], "request", 7, 0) == 7);
        begin_wait(&w, fds[0], how);
        /* Unread bytes make the close a reset. */
        close_peer(fds[1]);
        CHECK(pthread_join(w.thread, NULL) == 0);
        if (how == IN_RECV || how == IN_RECVMSG) CHECK(w.n == -1 && w.error == ECONNRESET);
        /* A send that queued some bytes first may report their number. */
        else if (how == IN_SEND) CHECK(w.n > 0 || (w.n == -1 && (w.error == EPIPE || w.error == ECONNRESET)));
        else CHECK(w.n == 1);
        if (!native && (how == IN_POLL_READ || how == IN_POLL_WRITE)) CHECK((w.events & (POLLERR | POLLHUP)) == (POLLERR | POLLHUP));
#ifndef __APPLE__
        if (how >= IN_EPOLL_READ) CHECK((w.events & (EPOLLERR | EPOLLHUP)) == (EPOLLERR | EPOLLHUP));
#endif
        if (how == IN_RECV || how == IN_RECVMSG) CHECK(socket_error(fds[0]) == 0);
        else if (how != IN_SEND) FAILS(recv(fds[0], &c, 1, 0), ECONNRESET);
        while (send(fds[0], "x", 1, MSG_NOSIGNAL) != -1) arrive();
        CHECK(errno == EPIPE || errno == ECONNRESET);
        CHECK(close(fds[0]) == 0);
    }
    /* The peer's close alone ends a receive. A poll that asks for nothing,
     * and an edge-triggered one that has seen the end of file, wait for the
     * reset that this end's own send causes. macOS does not end the poll. */
    connection(fds);
    begin_wait(&w, fds[0], IN_RECV);
    close_peer(fds[1]);
    CHECK(pthread_join(w.thread, NULL) == 0 && w.n == 0);
    CHECK(close(fds[0]) == 0);
    if (native) return;
    for (int how = IN_POLL_NONE; how <= IN_EPOLL_EDGE; how++) {
        connection(fds);
        close_peer(fds[1]);
        begin_wait(&w, fds[0], how);
        CHECK(send_by(fds[0], 1) == 4);
        CHECK(pthread_join(w.thread, NULL) == 0 && w.n == 1);
        CHECK((w.events & (POLLERR | POLLHUP)) == (POLLERR | POLLHUP));
        CHECK(close(fds[0]) == 0);
    }
}

/* ---- What is not a reset. ---- */

static void half_closes(void)
{
    char buf[8];
    int fds[2];
    /* The peer stopped sending; it still receives. */
    connection(fds);
    CHECK(shutdown(fds[1], SHUT_WR) == 0);
    arrive();
    CHECK(recv(fds[0], buf, sizeof buf, 0) == 0);
    for (int i = 0; i < 3; i++) {
        CHECK(send(fds[0], "abcd", 4, 0) == 4);
        CHECK(recv(fds[1], buf, 4, MSG_WAITALL) == 4 && memcmp(buf, "abcd", 4) == 0);
    }
    CHECK(socket_error(fds[0]) == 0 && !(polled(fds[0], POLLOUT) & POLLERR));
    /* Its close then makes a later send a reset. */
    close_peer(fds[1]);
    CHECK(send_by(fds[0], 0) == 4);
    FAILS(send(fds[0], "x", 1, MSG_NOSIGNAL), EPIPE);
    FAILS(recv(fds[0], buf, sizeof buf, 0), ECONNRESET);
    CHECK(close(fds[0]) == 0);

    /* The peer stopped receiving. POSIX says only that its own receives are
     * disabled: Kandelo, like Linux, tells the sender nothing, while macOS 27
     * resets the connection at the next bytes. */
    connection(fds);
    CHECK(shutdown(fds[1], SHUT_RD) == 0);
    if (!native) {
        for (int i = 0; i < 3; i++) CHECK(send(fds[0], "abcd", 4, 0) == 4);
        CHECK(socket_error(fds[0]) == 0 && polled(fds[0], POLLIN | POLLOUT) == POLLOUT);
    }
    CHECK(send(fds[1], "reply", 5, 0) == 5);
    CHECK(recv(fds[0], buf, 5, MSG_WAITALL) == 5);
    close_peer(fds[1]);
    CHECK(recv(fds[0], buf, sizeof buf, 0) == 0);
    CHECK(send_by(fds[0], 0) == 4);
    FAILS(send(fds[0], "x", 1, MSG_NOSIGNAL), EPIPE);
    CHECK(close(fds[0]) == 0);

    /* This end finished sending first: both ends end in order. */
    connection(fds);
    CHECK(send(fds[0], "last", 4, 0) == 4 && shutdown(fds[0], SHUT_WR) == 0);
    CHECK(recv(fds[1], buf, 4, MSG_WAITALL) == 4 && recv(fds[1], buf, 1, 0) == 0);
    CHECK(send(fds[1], "reply", 5, 0) == 5);
    close_peer(fds[1]);
    CHECK(recv(fds[0], buf, 5, MSG_WAITALL) == 5 && recv(fds[0], buf, 1, 0) == 0);
    CHECK(socket_error(fds[0]) == 0);
    CHECK(close(fds[0]) == 0);
}

/* ---- Other processes. ---- */

static void processes(void)
{
    char c;
    int fds[2], hold[2], status;
    /* The peer's process exits or is killed, having read all it was sent or
     * not. */
    for (int kind = 0; kind < 4; kind++) {
        int killed = kind & 1, leaves_bytes = kind & 2;
        connection(fds);
        pid_t pid = fork();
        CHECK(pid >= 0);
        if (pid == 0) {
            CHECK(close(fds[0]) == 0);
            CHECK(send(fds[1], "r", 1, 0) == 1);
            if (leaves_bytes) CHECK(recv(fds[1], &c, 1, MSG_PEEK) == 1);
            if (killed) for (;;) pause();
            _exit(0);
        }
        CHECK(close(fds[1]) == 0);
        if (leaves_bytes) CHECK(send(fds[0], "request", 7, 0) == 7);
        CHECK(recv(fds[0], &c, 1, 0) == 1 && c == 'r');
        if (killed) {
            /* By now it waits in pause: the bytes it was to see are there. */
            sleep_ms(50);
            CHECK(kill(pid, SIGKILL) == 0);
        }
        CHECK(waitpid(pid, &status, 0) == pid);
        CHECK(killed ? WIFSIGNALED(status) : WIFEXITED(status) && WEXITSTATUS(status) == 0);
        arrive();
        if (!leaves_bytes) {
            CHECK(recv(fds[0], &c, 1, 0) == 0);
            CHECK(send_by(fds[0], 1) == 4);
            FAILS(send(fds[0], "x", 1, MSG_NOSIGNAL), EPIPE);
        }
        FAILS(recv(fds[0], &c, 1, 0), ECONNRESET);
        CHECK(close(fds[0]) == 0);
    }
    /* A forked copy of the peer's descriptor keeps the connection whole;
     * only the last close ends it. */
    connection(fds);
    CHECK(pipe(hold) == 0);
    pid_t pid = fork();
    CHECK(pid >= 0);
    if (pid == 0) {
        char buf[8];
        CHECK(close(fds[0]) == 0 && close(hold[1]) == 0);
        CHECK(read(hold[0], buf, 1) == 0);
        CHECK(recv(fds[1], buf, 8, MSG_WAITALL) == 8);
        _exit(0);
    }
    CHECK(close(hold[0]) == 0);
    close_peer(fds[1]);
    CHECK(send_by(fds[0], 0) == 4 && send_by(fds[0], 1) == 4);
    CHECK(socket_error(fds[0]) == 0 && polled(fds[0], POLLIN | POLLOUT) == POLLOUT);
    CHECK(close(hold[1]) == 0);
    CHECK(waitpid(pid, &status, 0) == pid && WIFEXITED(status) && WEXITSTATUS(status) == 0);
    arrive();
    CHECK(recv(fds[0], &c, 1, 0) == 0);
    /* This end's copies share the connection's one pending error. */
    pid = fork();
    CHECK(pid >= 0);
    if (pid == 0) _exit(send_by(fds[0], 0) == 4 ? 0 : 1);
    CHECK(waitpid(pid, &status, 0) == pid && WIFEXITED(status) && WEXITSTATUS(status) == 0);
    FAILS(send(fds[0], "x", 1, MSG_NOSIGNAL), EPIPE);
    CHECK(socket_error(fds[0]) == ECONNRESET && socket_error(fds[0]) == 0);
    CHECK(close(fds[0]) == 0);
}

/* A closed Unix peer is known at once, and nothing resets. */
static void unix_sockets(void)
{
    char buf[8];
    int fds[2];
    CHECK(socketpair(AF_UNIX, SOCK_STREAM, 0, fds) == 0);
    CHECK(send(fds[1], "reply", 5, 0) == 5);
    CHECK(close(fds[1]) == 0);
    CHECK(selected(fds[0]) == 3);
    sigpipes = 0;
    FAILS(send(fds[0], "x", 1, 0), EPIPE);
    CHECK(sigpipes == 1);
    CHECK(socket_error(fds[0]) == 0);
    CHECK(recv(fds[0], buf, sizeof buf, 0) == 5 && recv(fds[0], buf, sizeof buf, 0) == 0);
    CHECK(close(fds[0]) == 0);
}

int main(int argc, char **argv)
{
    static const struct { const char *name; void (*run)(void); } groups[] = {
        { "sends", sends }, { "received", received }, { "unread", unread }, { "ready", ready },
        { "waiting", waiting }, { "half-closes", half_closes }, { "processes", processes },
        { "unix", unix_sockets },
    };
    struct sigaction action = { .sa_handler = on_sigpipe };
    CHECK(sigaction(SIGPIPE, &action, NULL) == 0);
    int ran = 0;
    for (size_t i = 0; i < sizeof groups / sizeof *groups; i++) {
        if (argc == 2 && strcmp(argv[1], "all") != 0 && strcmp(argv[1], groups[i].name) != 0) continue;
        groups[i].run();
        ran++;
    }
    CHECK(ran > 0);
    puts("ok");
    return 0;
}
