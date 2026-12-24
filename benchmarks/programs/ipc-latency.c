/* ipc-latency.c — Measure waits and transfers between threads of execution.
 *
 * Unix stream sockets (64-byte messages unless noted):
 *   unix_send_recv_us_per_op  — send then recv in one thread; nothing waits
 *   unix_message_us_per_op    — the same with sendmsg and recvmsg
 *   unix_round_trip_us        — a message to another process and back, both
 *                               sides in blocking recv
 *   unix_mbps                 — 16 MiB from another process, 16 KiB a call
 *
 * eventfd counters:
 *   eventfd_write_read_us_per_op — write then read in one thread
 *   eventfd_round_trip_us        — wake another process and wait for its
 *                                  answer, both sides in blocking read
 */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/eventfd.h>
#include <sys/socket.h>
#include <sys/uio.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define PAIRS 5000
#define ROUND_TRIPS 3000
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

static void one_thread(void) {
    int fds[2];
    char buf[MESSAGE] = { 0 };
    must(socketpair(AF_UNIX, SOCK_STREAM, 0, fds) == 0, "socketpair");
    double start = now_us();
    for (int i = 0; i < PAIRS; i++) {
        must(send(fds[0], buf, MESSAGE, 0) == MESSAGE, "send");
        must(recv(fds[1], buf, MESSAGE, 0) == MESSAGE, "recv");
    }
    printf("unix_send_recv_us_per_op=%f\n", (now_us() - start) / (2 * PAIRS));

    struct iovec iov = { buf, MESSAGE };
    struct msghdr msg = { .msg_iov = &iov, .msg_iovlen = 1 };
    start = now_us();
    for (int i = 0; i < PAIRS; i++) {
        must(sendmsg(fds[0], &msg, 0) == MESSAGE, "sendmsg");
        must(recvmsg(fds[1], &msg, 0) == MESSAGE, "recvmsg");
    }
    printf("unix_message_us_per_op=%f\n", (now_us() - start) / (2 * PAIRS));
    close(fds[0]);
    close(fds[1]);
}

/* Fork a peer that holds the other end of a new socket pair. */
static pid_t peer(int *fd) {
    int fds[2];
    must(socketpair(AF_UNIX, SOCK_STREAM, 0, fds) == 0, "socketpair");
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

static void round_trips(void) {
    char buf[MESSAGE] = { 0 };
    int fd;
    pid_t pid = peer(&fd);
    if (pid == 0) {
        while (recv(fd, buf, MESSAGE, 0) == MESSAGE)
            must(send(fd, buf, MESSAGE, 0) == MESSAGE, "echo");
        _exit(0);
    }
    double start = 0;
    for (int i = -200; i < ROUND_TRIPS; i++) {
        if (i == 0) start = now_us();
        must(send(fd, buf, MESSAGE, 0) == MESSAGE, "send");
        must(recv(fd, buf, MESSAGE, 0) == MESSAGE, "recv");
    }
    printf("unix_round_trip_us=%f\n", (now_us() - start) / ROUND_TRIPS);
    close(fd);
    reap(pid);
}

static void bulk(void) {
    static char buf[CHUNK];
    int fd;
    pid_t pid = peer(&fd);
    if (pid == 0) {
        for (size_t sent = 0; sent < BULK; ) {
            size_t want = BULK - sent < CHUNK ? BULK - sent : CHUNK;
            ssize_t n = send(fd, buf, want, 0);
            must(n > 0, "send");
            sent += n;
        }
        _exit(0);
    }
    must(recv(fd, buf, 1, 0) == 1, "recv");
    double start = now_us();
    size_t received = 1;
    ssize_t n;
    while ((n = recv(fd, buf, CHUNK, 0)) > 0) received += n;
    must(received == BULK, "bulk");
    printf("unix_mbps=%f\n", (BULK / 1048576.0) / ((now_us() - start) / 1e6));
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

int main(void) {
    one_thread();
    round_trips();
    bulk();
    counters();
    return 0;
}
