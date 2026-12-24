/*
 * Accepting connections, and the calls that set up sockets and epoll sets,
 * through the in-thread kernel (docs/in-thread-kernel.md). argv[1] is
 * "direct" (default) or "mixed", in which the client process attaches a
 * System V segment and so makes every call on the channel, as in
 * direct-syscall-stream.c. The exchanges are lockstep and wait without a
 * timeout, so a lost wakeup hangs the program.
 *
 * Prints "ok" when every check passes.
 *
 * WHY C: the test exercises these calls as C programs make them, through
 * musl and its syscall glue.
 */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <netinet/in.h>
#include <netinet/tcp.h>
#include <pthread.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/epoll.h>
#include <sys/ipc.h>
#include <sys/shm.h>
#include <sys/socket.h>
#include <sys/un.h>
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

enum { ROUNDS = 200, THREADS = 4 };

static int mixed;

static void sleep_ms(long ms)
{
    struct timespec t = { ms / 1000, (ms % 1000) * 1000000L };
    while (nanosleep(&t, &t) != 0 && errno == EINTR) {}
}

/* ---- A listener of either family, and a client of it. ---- */

struct listener {
    int fd, tcp;
    socklen_t len;
    union { struct sockaddr any; struct sockaddr_un un; struct sockaddr_in in; } name;
};

static struct listener listen_on(int tcp)
{
    struct listener l = { .tcp = tcp };
    if (tcp) {
        l.name.in = (struct sockaddr_in){ .sin_family = AF_INET, .sin_addr.s_addr = htonl(INADDR_LOOPBACK) };
        l.len = sizeof l.name.in;
    } else {
        l.name.un = (struct sockaddr_un){ .sun_family = AF_UNIX, .sun_path = "/tmp/direct-accept" };
        l.len = sizeof l.name.un;
        unlink(l.name.un.sun_path);
    }
    l.fd = socket(l.name.any.sa_family, SOCK_STREAM, 0);
    CHECK(l.fd >= 0 && bind(l.fd, &l.name.any, l.len) == 0 && listen(l.fd, 64) == 0);
    if (tcp) CHECK(getsockname(l.fd, &l.name.any, &l.len) == 0 && l.name.in.sin_port != 0);
    return l;
}

static int client_of(const struct listener *l)
{
    int fd = socket(l->name.any.sa_family, SOCK_STREAM, 0);
    CHECK(fd >= 0 && connect(fd, &l->name.any, l->len) == 0);
    return fd;
}

static void reap(pid_t pid)
{
    int status;
    CHECK(waitpid(pid, &status, 0) == pid);
    CHECK(WIFEXITED(status) && WEXITSTATUS(status) == 0);
}

/* The client connects only after the previous answer, so the server always
 * waits in accept. */
static void lockstep(int tcp)
{
    struct listener l = listen_on(tcp);
    pid_t pid = fork();
    CHECK(pid >= 0);
    if (pid == 0) {
        if (mixed) {
            int segment = shmget(IPC_PRIVATE, 4096, IPC_CREAT | 0600);
            CHECK(segment >= 0 && shmat(segment, NULL, 0) != (void *)-1);
            CHECK(shmctl(segment, IPC_RMID, NULL) == 0);
        }
        for (int i = 0; i < ROUNDS; i++) {
            unsigned char byte = i, answer;
            int fd = client_of(&l);
            CHECK(write(fd, &byte, 1) == 1 && read(fd, &answer, 1) == 1 && answer == (unsigned char)~byte);
            CHECK(close(fd) == 0);
        }
        _exit(0);
    }
    for (int i = 0; i < ROUNDS; i++) {
        struct sockaddr_storage peer, again;
        socklen_t len = sizeof peer, len2 = sizeof again;
        unsigned char byte;
        memset(&peer, 0x55, sizeof peer);
        int fd = i % 2 ? accept4(l.fd, (struct sockaddr *)&peer, &len, SOCK_CLOEXEC) : accept(l.fd, NULL, NULL);
        CHECK(fd >= 0 && fcntl(fd, F_GETFD) == (i % 2 ? FD_CLOEXEC : 0));
        CHECK(getpeername(fd, (struct sockaddr *)&again, &len2) == 0);
        if (i % 2) {
            CHECK(len == len2 && memcmp(&peer, &again, len) == 0);
            CHECK(peer.ss_family == l.name.any.sa_family);
            /* Bytes past the address are the program's own. */
            CHECK(((unsigned char *)&peer)[len] == 0x55);
        }
        CHECK(read(fd, &byte, 1) == 1 && byte == (unsigned char)i);
        byte = ~byte;
        CHECK(write(fd, &byte, 1) == 1 && close(fd) == 0);
    }
    reap(pid);
    CHECK(close(l.fd) == 0);
}

/* Threads that share a listener each get their own connections. */
static struct listener shared;
static int taken[ROUNDS];
static void *serve_shared(void *arg)
{
    (void)arg;
    for (;;) {
        unsigned char index;
        int fd = accept(shared.fd, NULL, NULL);
        CHECK(fd >= 0 && read(fd, &index, 1) == 1 && close(fd) == 0);
        if (index == 255) return NULL;
        __atomic_add_fetch(&taken[index], 1, __ATOMIC_RELAXED);
    }
}

static void several_threads(void)
{
    pthread_t threads[THREADS];
    shared = listen_on(1);
    for (int i = 0; i < THREADS; i++) CHECK(pthread_create(&threads[i], NULL, serve_shared, NULL) == 0);
    for (int i = 0; i < ROUNDS + THREADS; i++) {
        unsigned char index = i < ROUNDS ? i : 255;
        int fd = client_of(&shared);
        CHECK(write(fd, &index, 1) == 1 && close(fd) == 0);
    }
    for (int i = 0; i < THREADS; i++) CHECK(pthread_join(threads[i], NULL) == 0);
    for (int i = 0; i < ROUNDS; i++) CHECK(taken[i] == 1);
    CHECK(close(shared.fd) == 0);
}

/* ---- What ends a waiting accept. ---- */

struct sleeper { pthread_t thread; int fd, ready[2], result, error; };

static void *sleep_in_accept(void *arg)
{
    struct sleeper *s = arg;
    CHECK(write(s->ready[1], "r", 1) == 1);
    s->result = accept(s->fd, NULL, NULL);
    s->error = errno;
    return NULL;
}

static void begin(struct sleeper *s, int fd)
{
    char c;
    s->fd = fd;
    CHECK(pipe(s->ready) == 0 && pthread_create(&s->thread, NULL, sleep_in_accept, s) == 0);
    CHECK(read(s->ready[0], &c, 1) == 1);
    sleep_ms(30); /* let it enter the call; either order must work */
}

static void end(struct sleeper *s, void **result)
{
    CHECK(pthread_join(s->thread, result) == 0);
    CHECK(close(s->ready[0]) == 0 && close(s->ready[1]) == 0);
}

static volatile sig_atomic_t handled;
static void on_signal(int sig) { (void)sig; handled++; }

static void interruptions(void)
{
    struct listener l = listen_on(1), other = listen_on(1);
    struct sleeper s;
    void *result;
    struct sigaction action = { .sa_handler = on_signal };
    CHECK(sigaction(SIGUSR1, &action, NULL) == 0);
    begin(&s, l.fd);
    CHECK(pthread_kill(s.thread, SIGUSR1) == 0);
    end(&s, NULL);
    CHECK(s.result == -1 && s.error == EINTR && handled == 1);

    action.sa_flags = SA_RESTART;
    CHECK(sigaction(SIGUSR1, &action, NULL) == 0);
    begin(&s, l.fd);
    CHECK(pthread_kill(s.thread, SIGUSR1) == 0);
    while (handled < 2) sleep_ms(1);
    int client = client_of(&l);
    end(&s, NULL);
    CHECK(s.result >= 0 && close(s.result) == 0 && close(client) == 0);

    begin(&s, l.fd);
    CHECK(pthread_cancel(s.thread) == 0);
    end(&s, &result);
    CHECK(result == PTHREAD_CANCELED);

    /* Another thread reuses the descriptor's number: the call that was
     * already waiting keeps the listener it named. */
    int same = dup(l.fd);
    CHECK(same >= 0);
    begin(&s, l.fd);
    CHECK(dup2(other.fd, l.fd) == l.fd);
    client = client_of(&other);
    int wanted = client_of(&(struct listener){ .name = l.name, .len = l.len });
    end(&s, NULL);
    CHECK(s.result >= 0 && write(wanted, "w", 1) == 1);
    char c;
    CHECK(read(s.result, &c, 1) == 1 && c == 'w');
    CHECK(close(s.result) == 0 && close(wanted) == 0 && close(client) == 0);

    CHECK(close(same) == 0 && close(l.fd) == 0 && close(other.fd) == 0);
}

/* A default action ends a process whose thread is asleep in accept. */
static void killed_while_asleep(void)
{
    int status;
    struct listener l = listen_on(0);
    pid_t pid = fork();
    CHECK(pid >= 0);
    if (pid == 0) _exit(accept(l.fd, NULL, NULL) >= 0);
    sleep_ms(200);
    CHECK(kill(pid, SIGTERM) == 0);
    CHECK(waitpid(pid, &status, 0) == pid && WIFSIGNALED(status) && WTERMSIG(status) == SIGTERM);
    /* The connection it did not take is still there for another. */
    int client = client_of(&l), fd = accept(l.fd, NULL, NULL);
    CHECK(fd >= 0 && close(fd) == 0 && close(client) == 0 && close(l.fd) == 0);
}

static void arguments(void)
{
    struct listener l = listen_on(1);
    struct sockaddr_in peer;
    socklen_t len = 4;
    int pair[2], value = 0;
    CHECK(fcntl(l.fd, F_GETFL) == O_RDWR && fcntl(l.fd, F_SETFL, O_NONBLOCK) == 0);
    CHECK(fcntl(l.fd, F_GETFL) == (O_RDWR | O_NONBLOCK));
    CHECK(accept(l.fd, NULL, NULL) == -1 && errno == EAGAIN);
    int client = client_of(&l);
    /* Too little room: the address is cut and its whole length returned. */
    memset(&peer, 0x55, sizeof peer);
    int fd = accept4(l.fd, (struct sockaddr *)&peer, &len, SOCK_NONBLOCK);
    CHECK(fd >= 0 && len == sizeof peer && peer.sin_family == AF_INET && peer.sin_addr.s_addr == 0x55555555);
    CHECK(fcntl(fd, F_GETFL) == (O_RDWR | O_NONBLOCK));
    CHECK(fcntl(fd, F_SETFD, FD_CLOEXEC) == 0 && fcntl(fd, F_GETFD) == FD_CLOEXEC);

    len = sizeof value;
    value = 1;
    CHECK(setsockopt(fd, IPPROTO_TCP, TCP_NODELAY, &value, sizeof value) == 0);
    value = 0;
    CHECK(getsockopt(fd, IPPROTO_TCP, TCP_NODELAY, &value, &len) == 0 && value != 0);
    CHECK(getsockopt(fd, SOL_SOCKET, SO_ERROR, &value, &len) == 0 && value == 0);
    CHECK(getsockopt(fd, SOL_SOCKET, SO_TYPE, &value, &len) == 0 && value == SOCK_STREAM);

    /* Each half closes by itself. */
    char c;
    CHECK(shutdown(client, SHUT_WR) == 0);
    CHECK(read(fd, &c, 1) == 0);
    CHECK(write(fd, "s", 1) == 1 && read(client, &c, 1) == 1 && c == 's');
    CHECK(shutdown(fd, SHUT_RDWR) == 0 && read(client, &c, 1) == 0);
    CHECK(close(fd) == 0 && close(client) == 0 && close(l.fd) == 0);
    CHECK(socketpair(AF_UNIX, SOCK_STREAM, 0, pair) == 0);
    CHECK(shutdown(pair[0], SHUT_WR) == 0 && read(pair[1], &c, 1) == 0);

    CHECK(accept(pair[0], NULL, NULL) == -1 && errno == EINVAL);
    CHECK(accept(999, NULL, NULL) == -1 && errno == EBADF);
    CHECK(getpeername(999, (struct sockaddr *)&peer, &len) == -1 && errno == EBADF);
    CHECK(close(pair[0]) == 0 && close(pair[1]) == 0);
}

/* ---- Epoll sets. ---- */

struct waiter { pthread_t thread; int ep, n; struct epoll_event event; };
static void *wait_on(void *arg)
{
    struct waiter *w = arg;
    w->n = epoll_wait(w->ep, &w->event, 1, -1);
    return NULL;
}

static void epoll_sets(void)
{
    int fds[2], ep = epoll_create1(EPOLL_CLOEXEC);
    struct epoll_event event = { .events = EPOLLIN, .data.u64 = 0x1122334455667788 }, seen;
    CHECK(ep >= 0 && fcntl(ep, F_GETFD) == FD_CLOEXEC && pipe(fds) == 0);
    CHECK(epoll_create1(12345) == -1 && errno == EINVAL);
    CHECK(epoll_ctl(ep, EPOLL_CTL_MOD, fds[0], &event) == -1 && errno == ENOENT);
    CHECK(epoll_ctl(ep, EPOLL_CTL_ADD, fds[0], NULL) == -1 && errno == EFAULT);
    CHECK(epoll_ctl(ep, EPOLL_CTL_ADD, fds[0], &event) == 0);
    CHECK(epoll_ctl(ep, EPOLL_CTL_ADD, fds[0], &event) == -1 && errno == EEXIST);
    CHECK(epoll_ctl(ep, EPOLL_CTL_ADD, 999, &event) == -1 && errno == EBADF);
    CHECK(epoll_ctl(ep, 99, fds[0], &event) == -1 && errno == EINVAL);
    CHECK(write(fds[1], "x", 1) == 1);
    CHECK(epoll_wait(ep, &seen, 1, -1) == 1 && seen.events == EPOLLIN && seen.data.u64 == event.data.u64);
    CHECK(epoll_ctl(ep, EPOLL_CTL_DEL, fds[0], NULL) == 0 && epoll_wait(ep, &seen, 1, 0) == 0);

    /* A set with a UDP socket is waited for in the kernel Worker. What this
     * thread changes in its own Worker must still reach that waiter. */
    int udp = socket(AF_INET, SOCK_DGRAM, 0);
    struct waiter w = { .ep = ep };
    CHECK(udp >= 0 && epoll_ctl(ep, EPOLL_CTL_ADD, udp, &event) == 0);
    for (int change = 0; change < 2; change++) {
        CHECK(pthread_create(&w.thread, NULL, wait_on, &w) == 0);
        sleep_ms(50);
        event.data.u64 = 7 + change;
        CHECK(epoll_ctl(ep, change ? EPOLL_CTL_MOD : EPOLL_CTL_ADD, fds[0], &event) == 0);
        CHECK(pthread_join(w.thread, NULL) == 0 && w.n == 1 && w.event.data.u64 == 7u + change);
        event.events = 0;
        CHECK(epoll_ctl(ep, EPOLL_CTL_MOD, fds[0], &event) == 0);
        event.events = EPOLLIN;
    }
    CHECK(close(udp) == 0 && close(fds[0]) == 0 && close(fds[1]) == 0 && close(ep) == 0);
}

int main(int argc, char **argv)
{
    mixed = argc > 1 && strcmp(argv[1], "mixed") == 0;
    for (int tcp = 0; tcp < 2; tcp++) lockstep(tcp);
    several_threads();
    interruptions();
    killed_while_asleep();
    arguments();
    epoll_sets();
    printf("ok\n");
    return 0;
}
