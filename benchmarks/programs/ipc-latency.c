/* ipc-latency.c — Measure waits and transfers between threads of execution.
 *
 * Unix stream sockets (64-byte messages unless noted):
 *   unix_send_recv_us_per_op  — send then recv in one thread; nothing waits
 *   unix_message_us_per_op    — the same with sendmsg and recvmsg
 *   unix_fork_and_send_ms     — fork, and take 16 MiB from the new process
 *   unix_round_trip_us        — a message to another process and back, both
 *                               sides in blocking recv
 *   unix_mbps                 — 16 MiB from another process, 16 KiB a call,
 *                               after the messages
 * tcp_*: the same over TCP to a listener in the same computer, and
 *   tcp_connection_us         — connect, wait in epoll, accept with the
 *                               peer's address, set options, close both ends
 *
 * eventfd counters:
 *   eventfd_write_read_us_per_op — write then read in one thread
 *   eventfd_round_trip_us        — wake another process and wait for its
 *                                  answer, both sides in blocking read
 *
 * Waiting for one Unix stream socket to become readable:
 *   poll_wait_us, epoll_wait_us, select_wait_us
 *                                — as unix_round_trip_us, but each side
 *                                  waits in that call, with a timeout,
 *                                  before a recv that never blocks
 */
#include <fcntl.h>
#include <netinet/in.h>
#include <netinet/tcp.h>
#include <poll.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/epoll.h>
#include <sys/eventfd.h>
#include <sys/select.h>
#include <sys/socket.h>
#include <sys/uio.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define PAIRS 5000
#define ROUND_TRIPS 3000
#define CONNECTIONS 1000
#define MESSAGE 64
#define CHUNK (16 * 1024)
#define BULK (16 * 1024 * 1024)

static double now_us(void) {
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return ts.tv_sec * 1e6 + ts.tv_nsec / 1e3;
}

static void must(int ok, const char *what) {
    if (!ok) { perror(what); exit(1); }
}

/* A connected pair: Unix stream sockets, or both ends of a local TCP
 * connection. */
static void stream_pair(int tcp, int fds[2]) {
    if (!tcp) {
        must(socketpair(AF_UNIX, SOCK_STREAM, 0, fds) == 0, "socketpair");
        return;
    }
    struct sockaddr_in name = { .sin_family = AF_INET, .sin_addr.s_addr = htonl(INADDR_LOOPBACK) };
    socklen_t len = sizeof name;
    int listener = socket(AF_INET, SOCK_STREAM, 0);
    must(listener >= 0 && bind(listener, (struct sockaddr *)&name, len) == 0 && listen(listener, 1) == 0
        && getsockname(listener, (struct sockaddr *)&name, &len) == 0, "listen");
    fds[0] = socket(AF_INET, SOCK_STREAM, 0);
    must(fds[0] >= 0 && connect(fds[0], (struct sockaddr *)&name, sizeof name) == 0, "connect");
    must((fds[1] = accept(listener, NULL, NULL)) >= 0, "accept");
    close(listener);
}

/* One server's work for a connection, with the client in the same thread. */
static void connections(void) {
    struct sockaddr_in name = { .sin_family = AF_INET, .sin_addr.s_addr = htonl(INADDR_LOOPBACK) }, peer;
    socklen_t len = sizeof name;
    int listener = socket(AF_INET, SOCK_STREAM, 0), ep = epoll_create1(0), on = 1;
    struct epoll_event event = { .events = EPOLLIN };
    must(listener >= 0 && bind(listener, (struct sockaddr *)&name, len) == 0 && listen(listener, 8) == 0
        && getsockname(listener, (struct sockaddr *)&name, &len) == 0
        && epoll_ctl(ep, EPOLL_CTL_ADD, listener, &event) == 0, "listen");
    double start = 0;
    for (int i = -50; i < CONNECTIONS; i++) {
        if (i == 0) start = now_us();
        int client = socket(AF_INET, SOCK_STREAM, 0);
        must(client >= 0 && connect(client, (struct sockaddr *)&name, sizeof name) == 0, "connect");
        must(epoll_wait(ep, &event, 1, -1) == 1, "epoll_wait");
        len = sizeof peer;
        int fd = accept(listener, (struct sockaddr *)&peer, &len);
        must(fd >= 0 && fcntl(fd, F_SETFL, O_NONBLOCK) == 0
            && setsockopt(fd, IPPROTO_TCP, TCP_NODELAY, &on, sizeof on) == 0, "accept");
        event.events = EPOLLIN;
        must(epoll_ctl(ep, EPOLL_CTL_ADD, fd, &event) == 0 && close(fd) == 0 && close(client) == 0, "close");
    }
    printf("tcp_connection_us=%f\n", (now_us() - start) / CONNECTIONS);
    close(listener);
    close(ep);
}

static const char *family(int tcp) { return tcp ? "tcp" : "unix"; }

static void one_thread(int tcp) {
    int fds[2];
    char buf[MESSAGE] = { 0 };
    stream_pair(tcp, fds);
    double start = now_us();
    for (int i = 0; i < PAIRS; i++) {
        must(send(fds[0], buf, MESSAGE, 0) == MESSAGE, "send");
        must(recv(fds[1], buf, MESSAGE, 0) == MESSAGE, "recv");
    }
    printf("%s_send_recv_us_per_op=%f\n", family(tcp), (now_us() - start) / (2 * PAIRS));

    struct iovec iov = { buf, MESSAGE };
    struct msghdr msg = { .msg_iov = &iov, .msg_iovlen = 1 };
    start = now_us();
    for (int i = 0; i < PAIRS; i++) {
        must(sendmsg(fds[0], &msg, 0) == MESSAGE, "sendmsg");
        must(recvmsg(fds[1], &msg, 0) == MESSAGE, "recvmsg");
    }
    printf("%s_message_us_per_op=%f\n", family(tcp), (now_us() - start) / (2 * PAIRS));
    close(fds[0]);
    close(fds[1]);
}

/* Fork a peer that holds the other end of a new pair. */
static pid_t peer(int tcp, int *fd) {
    int fds[2];
    stream_pair(tcp, fds);
    fflush(stdout);
    pid_t pid = fork();
    must(pid >= 0, "fork");
    *fd = fds[pid == 0];
    close(fds[pid != 0]);
    return pid;
}

static void reap(pid_t pid) {
    int status;
    must(waitpid(pid, &status, 0) == pid && status == 0, "peer");
}

static void send_bulk(int fd) {
    static char buf[CHUNK];
    for (size_t sent = 0; sent < BULK; ) {
        size_t want = BULK - sent < CHUNK ? BULK - sent : CHUNK;
        ssize_t n = send(fd, buf, want, 0);
        must(n > 0, "send");
        sent += n;
    }
}

/* Take the rest of a transfer, of which `received` bytes have come. */
static void recv_bulk(int fd, size_t received) {
    static char buf[CHUNK];
    while (received < BULK) {
        size_t want = BULK - received < CHUNK ? BULK - received : CHUNK;
        ssize_t n = recv(fd, buf, want, 0);
        must(n > 0, "recv");
        received += n;
    }
}

/* WHY one peer for all three: after a fork, the host still has work to do in
 * the background. A transfer takes about 10 ms, so most of it would share the
 * processor with that work, and would seem slower the earlier fork returns.
 * The first transfer is timed together with the fork. By the time of the
 * second one, the peer has answered all the messages. */
static void other_process(int tcp) {
    char buf[MESSAGE] = { 0 };
    int fd;
    double start = now_us();
    pid_t pid = peer(tcp, &fd);
    if (pid == 0) {
        send_bulk(fd);
        for (int i = -200; i < ROUND_TRIPS; i++)
            must(recv(fd, buf, MESSAGE, 0) == MESSAGE && send(fd, buf, MESSAGE, 0) == MESSAGE, "echo");
        send_bulk(fd);
        _exit(0);
    }
    recv_bulk(fd, 0);
    printf("%s_fork_and_send_ms=%f\n", family(tcp), (now_us() - start) / 1e3);

    for (int i = -200; i < ROUND_TRIPS; i++) {
        if (i == 0) start = now_us();
        must(send(fd, buf, MESSAGE, 0) == MESSAGE, "send");
        must(recv(fd, buf, MESSAGE, 0) == MESSAGE, "recv");
    }
    printf("%s_round_trip_us=%f\n", family(tcp), (now_us() - start) / ROUND_TRIPS);

    must(recv(fd, buf, 1, 0) == 1, "recv");
    start = now_us();
    recv_bulk(fd, 1);
    printf("%s_mbps=%f\n", family(tcp), (BULK / 1048576.0) / ((now_us() - start) / 1e6));
    close(fd);
    reap(pid);
}

static void counters(void) {
    eventfd_t value;
    int ping = eventfd(0, 0), pong = eventfd(0, 0);
    must(ping >= 0 && pong >= 0, "eventfd");
    double start = now_us();
    for (int i = 0; i < PAIRS; i++) {
        must(eventfd_write(ping, 1) == 0, "eventfd_write");
        must(eventfd_read(ping, &value) == 0, "eventfd_read");
    }
    printf("eventfd_write_read_us_per_op=%f\n", (now_us() - start) / (2 * PAIRS));

    fflush(stdout);
    pid_t pid = fork();
    must(pid >= 0, "fork");
    if (pid == 0) {
        for (int i = -200; i < ROUND_TRIPS; i++)
            must(eventfd_read(ping, &value) == 0 && eventfd_write(pong, 1) == 0, "answer");
        _exit(0);
    }
    for (int i = -200; i < ROUND_TRIPS; i++) {
        if (i == 0) start = now_us();
        must(eventfd_write(ping, 1) == 0 && eventfd_read(pong, &value) == 0, "round trip");
    }
    printf("eventfd_round_trip_us=%f\n", (now_us() - start) / ROUND_TRIPS);
    reap(pid);
    close(ping);
    close(pong);
}

enum { POLL, EPOLL, SELECT };

static void await_readable(int how, int fd, int ep) {
    struct epoll_event event;
    if (how == SELECT) {
        fd_set reads;
        struct timeval limit = { 60, 0 };
        FD_ZERO(&reads);
        FD_SET(fd, &reads);
        must(select(fd + 1, &reads, NULL, NULL, &limit) == 1, "select");
        return;
    }
    struct pollfd entry = { fd, POLLIN, 0 };
    must((how == EPOLL ? epoll_wait(ep, &event, 1, 60000) : poll(&entry, 1, 60000)) == 1, "wait");
}

static void readiness(int how) {
    char buf[MESSAGE] = { 0 };
    int fd, ep = -1;
    pid_t pid = peer(0, &fd);
    if (how == EPOLL) {
        struct epoll_event event = { .events = EPOLLIN };
        must((ep = epoll_create1(0)) >= 0 && epoll_ctl(ep, EPOLL_CTL_ADD, fd, &event) == 0, "epoll");
    }
    if (pid == 0) {
        for (;;) {
            await_readable(how, fd, ep);
            if (recv(fd, buf, MESSAGE, MSG_DONTWAIT) != MESSAGE) _exit(0);
            must(send(fd, buf, MESSAGE, 0) == MESSAGE, "echo");
        }
    }
    double start = 0;
    for (int i = -200; i < ROUND_TRIPS; i++) {
        if (i == 0) start = now_us();
        must(send(fd, buf, MESSAGE, 0) == MESSAGE, "send");
        await_readable(how, fd, ep);
        must(recv(fd, buf, MESSAGE, MSG_DONTWAIT) == MESSAGE, "recv");
    }
    printf("%s_wait_us=%f\n", how == POLL ? "poll" : how == EPOLL ? "epoll" : "select", (now_us() - start) / ROUND_TRIPS);
    close(fd);
    reap(pid);
    if (how == EPOLL) close(ep);
}

int main(void) {
    for (int tcp = 0; tcp < 2; tcp++) {
        one_thread(tcp);
        other_process(tcp);
    }
    connections();
    counters();
    readiness(POLL);
    readiness(EPOLL);
    readiness(SELECT);
    return 0;
}
