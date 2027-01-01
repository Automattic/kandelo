/*
 * A server that waits, in its own Worker, for connections and bytes from
 * outside the computer (docs/in-thread-kernel.md). The host moves those bytes
 * between its connection and kernel pipes: poll and epoll_wait on the
 * listener and on an accepted connection must see what it does, and the
 * server's own transfers must tell the kernel Worker to move more.
 *
 * argv[1] is the port, argv[2] the number of HTTP requests to answer. Each
 * answer is larger than the socket buffer, so the server also waits for the
 * host to make room. Every second connection is served by a forked child,
 * whose copy of the socket must still be known as an outside one.
 *
 * WHY C: the test exercises these calls as C programs make them, through
 * musl and its syscall glue.
 */
#include <errno.h>
#include <fcntl.h>
#include <netinet/in.h>
#include <poll.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/epoll.h>
#include <sys/socket.h>
#include <sys/wait.h>
#include <unistd.h>

#define CHECK(cond)                                                         \
    do {                                                                    \
        if (!(cond)) {                                                      \
            fprintf(stderr, "FAIL line %d: %s (errno %d)\n", __LINE__, #cond, errno); \
            _exit(1);                                                       \
        }                                                                   \
    } while (0)

enum { BODY = 300000 };

/* Wait without a timeout: a missed change hangs the test. */
static void await(int fd, short events, int use_epoll)
{
    if (!use_epoll) {
        struct pollfd entry = { fd, events, 0 };
        CHECK(poll(&entry, 1, -1) == 1 && (entry.revents & events));
        return;
    }
    struct epoll_event event = { .events = (unsigned short)events }, seen;
    int ep = epoll_create1(0);
    CHECK(ep >= 0 && epoll_ctl(ep, EPOLL_CTL_ADD, fd, &event) == 0);
    CHECK(epoll_wait(ep, &seen, 1, -1) == 1 && (seen.events & events));
    CHECK(close(ep) == 0);
}

static void serve(int fd, int use_epoll)
{
    static char body[BODY + 128];
    char request[4096] = "";
    size_t len = 0;
    CHECK(fcntl(fd, F_SETFL, O_NONBLOCK) == 0);
    while (!strstr(request, "\r\n\r\n")) {
        ssize_t n = read(fd, request + len, sizeof request - 1 - len);
        if (n < 0) {
            CHECK(errno == EAGAIN);
            await(fd, POLLIN, use_epoll);
            continue;
        }
        CHECK(n > 0);
        len += n;
    }
    int head = snprintf(body, 128, "HTTP/1.1 200 OK\r\nContent-Length: %d\r\nConnection: close\r\n\r\n", BODY);
    memset(body + head, 'k', BODY);
    for (size_t sent = 0; sent < (size_t)head + BODY; ) {
        ssize_t n = write(fd, body + sent, head + BODY - sent);
        if (n < 0) {
            CHECK(errno == EAGAIN);
            await(fd, POLLOUT, use_epoll);
            continue;
        }
        sent += n;
    }
    CHECK(close(fd) == 0);
}

int main(int argc, char **argv)
{
    CHECK(argc == 3);
    struct sockaddr_in name = { .sin_family = AF_INET, .sin_port = htons(atoi(argv[1])) };
    int listener = socket(AF_INET, SOCK_STREAM, 0);
    CHECK(listener >= 0 && bind(listener, (struct sockaddr *)&name, sizeof name) == 0 && listen(listener, 8) == 0);
    for (int i = 0; i < atoi(argv[2]); i++) {
        int use_epoll = i / 2 % 2;
        await(listener, POLLIN, use_epoll);
        int fd = accept(listener, NULL, NULL);
        CHECK(fd >= 0);
        if (i % 2 == 0) {
            serve(fd, use_epoll);
            continue;
        }
        pid_t pid = fork();
        int status;
        CHECK(pid >= 0);
        if (pid == 0) {
            serve(fd, use_epoll);
            _exit(0);
        }
        CHECK(close(fd) == 0);
        CHECK(waitpid(pid, &status, 0) == pid && WIFEXITED(status) && WEXITSTATUS(status) == 0);
    }
    printf("ok\n");
    return 0;
}
