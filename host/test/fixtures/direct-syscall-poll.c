/*
 * poll, ppoll, epoll_wait and select through the in-thread kernel
 * (docs/in-thread-kernel.md). argv[1] is "direct" (default) or "mixed", in
 * which the child of each exchange attaches a System V segment and so makes
 * every later call on the channel while its parent stays in its
 * Worker, as in direct-syscall-stream.c. The exchanges are lockstep and wait
 * without a timeout, so a lost wakeup hangs the program.
 *
 * Checks that measure a wait's length bound it below by its timeout, and
 * above only where a broken deadline would at least add half a second.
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
#include <poll.h>
#include <pthread.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/epoll.h>
#include <sys/eventfd.h>
#include <sys/ipc.h>
#include <sys/select.h>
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

enum { ROUNDS = 1200 };

static int mixed;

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

static void watch(int ep, int fd, uint32_t events)
{
    struct epoll_event event = { .events = events, .data.fd = fd };
    CHECK(epoll_ctl(ep, EPOLL_CTL_ADD, fd, &event) == 0);
}

/* ---- Lockstep: wait for one of three descriptors, consume it, answer. ---- */

/* The three ways to be told: a socket, a pipe and an eventfd. */
struct side { int in[3], out[3]; };

static void tell(const struct side *me, int which)
{
    uint64_t one = 1;
    size_t len = which == 2 ? sizeof one : 1;
    CHECK(write(me->out[which], &one, len) == (ssize_t)len);
}

/* Wait with call number `how` until exactly one descriptor is readable, and
 * return which. */
static int wait_for_one(const struct side *me, int ep, int how)
{
    int ready = -1;
    if (how % 4 == 3) {
        fd_set reads, writes;
        int highest = 0;
        FD_ZERO(&reads);
        for (int i = 0; i < 3; i++) {
            FD_SET(me->in[i], &reads);
            if (me->in[i] > highest) highest = me->in[i];
        }
        FD_ZERO(&writes); /* an empty set comes back empty */
        CHECK(select(highest + 1, &reads, &writes, NULL, NULL) == 1);
        for (int i = 0; i < 3; i++) if (FD_ISSET(me->in[i], &reads)) ready = i;
        for (int fd = 0; fd <= highest; fd++) CHECK(!FD_ISSET(fd, &writes));
    } else if (how % 4 == 2) {
        struct epoll_event events[4];
        CHECK(epoll_wait(ep, events, 4, -1) == 1 && events[0].events == EPOLLIN);
        for (int i = 0; i < 3; i++) if (events[0].data.fd == me->in[i]) ready = i;
    } else {
        /* A negative number is ignored; its revents is cleared. */
        struct pollfd fds[4] = {
            { me->in[0], POLLIN, 0 }, { -1, POLLIN, 0x7f }, { me->in[1], POLLIN, 0 }, { me->in[2], POLLIN, 0 },
        };
        CHECK((how % 4 ? ppoll(fds, 4, NULL, NULL) : poll(fds, 4, -1)) == 1);
        CHECK(fds[1].revents == 0 && fds[1].fd == -1 && fds[1].events == POLLIN);
        for (int i = 0; i < 4; i++) if (fds[i].revents) {
            CHECK(fds[i].revents == POLLIN);
            ready = i ? i - 1 : 0;
        }
    }
    CHECK(ready >= 0);
    uint64_t value = 0;
    size_t len = ready == 2 ? sizeof value : 1;
    CHECK(read(me->in[ready], &value, len) == (ssize_t)len && value == 1);
    return ready;
}

static void lockstep(void)
{
    int sockets[2], there[2], back[2];
    CHECK(socketpair(AF_UNIX, SOCK_STREAM, 0, sockets) == 0 && pipe(there) == 0 && pipe(back) == 0);
    int ping = eventfd(0, 0), pong = eventfd(0, 0);
    CHECK(ping >= 0 && pong >= 0);
    pid_t pid = start_peer();
    struct side me = pid == 0
        ? (struct side){ { sockets[1], there[0], ping }, { sockets[1], back[1], pong } }
        : (struct side){ { sockets[0], back[0], pong }, { sockets[0], there[1], ping } };
    int ep = epoll_create1(0);
    CHECK(ep >= 0);
    for (int i = 0; i < 3; i++) watch(ep, me.in[i], EPOLLIN);
    for (int i = 0; i < ROUNDS; i++) {
        if (pid != 0) tell(&me, i % 3);
        CHECK(wait_for_one(&me, ep, i / 3 + (pid == 0)) == (pid == 0 ? i % 3 : (i + 1) % 3));
        if (pid == 0) tell(&me, (i + 1) % 3);
    }
    if (pid == 0) _exit(0);
    reap(pid);
    int all[] = { sockets[0], sockets[1], there[0], there[1], back[0], back[1], ping, pong, ep };
    for (unsigned i = 0; i < sizeof all / sizeof *all; i++) CHECK(close(all[i]) == 0);
}

/* ---- One thread asleep in a wait, and what ends it. ---- */

enum how { POLL, PPOLL, EPOLL, SELECT, HOWS };

struct sleeper {
    pthread_t thread;
    enum how how;
    int fd, ready[2], timeout;
    short events;
    int n, error, revents;
    double took;
};

static void *sleep_in_wait(void *arg)
{
    struct sleeper *s = arg;
    struct pollfd entry = { s->fd, s->events, 0 };
    struct epoll_event event = { 0 };
    struct timespec limit = { s->timeout / 1000, s->timeout % 1000 * 1000000L };
    fd_set reads, writes, excepts;
    FD_ZERO(&reads);
    FD_ZERO(&writes);
    FD_ZERO(&excepts);
    if (s->events & POLLIN) FD_SET(s->fd, &reads);
    if (s->events & POLLOUT) FD_SET(s->fd, &writes);
    FD_SET(s->fd, &excepts);
    CHECK(write(s->ready[1], "r", 1) == 1);
    double start = now_ms();
    switch (s->how) {
    case POLL: s->n = poll(&entry, 1, s->timeout); break;
    case PPOLL: s->n = ppoll(&entry, 1, s->timeout < 0 ? NULL : &limit, NULL); break;
    case SELECT: s->n = pselect(s->fd + 1, &reads, &writes, &excepts, s->timeout < 0 ? NULL : &limit, NULL); break;
    default: s->n = epoll_wait(s->fd, &event, 1, s->timeout); break; /* fd is the epoll */
    }
    s->error = errno;
    s->took = now_ms() - start;
    s->revents = s->how == EPOLL ? (int)event.events : entry.revents;
    if (s->how == SELECT && s->n >= 0) {
        s->revents = (FD_ISSET(s->fd, &reads) ? POLLIN : 0) | (FD_ISSET(s->fd, &writes) ? POLLOUT : 0)
            | (FD_ISSET(s->fd, &excepts) ? POLLPRI : 0);
    }
    return NULL;
}

static void begin_sleep(struct sleeper *s, enum how how, int fd, short events, int timeout)
{
    char c;
    memset(s, 0, sizeof *s);
    s->how = how;
    s->fd = fd;
    s->events = events;
    s->timeout = timeout;
    CHECK(pipe(s->ready) == 0);
    CHECK(pthread_create(&s->thread, NULL, sleep_in_wait, s) == 0);
    CHECK(read(s->ready[0], &c, 1) == 1);
    sleep_ms(30); /* let it enter the call; either order must work */
}

static void end_sleep(struct sleeper *s, void **result)
{
    CHECK(pthread_join(s->thread, result) == 0);
    CHECK(close(s->ready[0]) == 0 && close(s->ready[1]) == 0);
}

static volatile sig_atomic_t handled;
static void on_signal(int sig) { (void)sig; handled++; }

static void catch(int flags)
{
    struct sigaction action = { .sa_handler = on_signal, .sa_flags = flags };
    CHECK(sigaction(SIGUSR1, &action, NULL) == 0);
    handled = 0;
}

static void signals_and_cancel(void)
{
    struct sleeper s;
    void *result;
    int fds[2], ep = epoll_create1(0);
    CHECK(pipe(fds) == 0 && ep >= 0);
    watch(ep, fds[0], EPOLLIN);
    for (int how = 0; how < HOWS; how++) {
        int fd = how == EPOLL ? ep : fds[0];
        catch(0);
        begin_sleep(&s, how, fd, POLLIN, -1);
        CHECK(pthread_kill(s.thread, SIGUSR1) == 0);
        end_sleep(&s, NULL);
        CHECK(s.n == -1 && s.error == EINTR && handled == 1);

        /* With SA_RESTART ppoll goes on waiting; the others still
         * return (crates/runtime-core/src/syscall_restart.rs). */
        catch(SA_RESTART);
        begin_sleep(&s, how, fd, POLLIN, -1);
        CHECK(pthread_kill(s.thread, SIGUSR1) == 0);
        while (!handled) sleep_ms(1);
        if (how == PPOLL) CHECK(write(fds[1], "x", 1) == 1);
        end_sleep(&s, NULL);
        if (how == PPOLL) {
            char c;
            CHECK(s.n == 1 && s.revents == POLLIN && read(fds[0], &c, 1) == 1);
        } else {
            CHECK(s.n == -1 && s.error == EINTR);
        }
        CHECK(handled == 1);

        begin_sleep(&s, how, fd, POLLIN, -1);
        CHECK(pthread_cancel(s.thread) == 0);
        end_sleep(&s, &result);
        CHECK(result == PTHREAD_CANCELED);
    }
    /* The cancelled and interrupted waits left nothing behind. */
    struct epoll_event event;
    CHECK(epoll_wait(ep, &event, 1, 0) == 0);
    CHECK(write(fds[1], "x", 1) == 1);
    CHECK(epoll_wait(ep, &event, 1, -1) == 1 && event.events == EPOLLIN);
    CHECK(close(ep) == 0 && close(fds[0]) == 0 && close(fds[1]) == 0);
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

/* A default action ends a process whose thread is asleep in a wait. */
static void killed_while_asleep(void)
{
    int fds[2], ep = epoll_create1(0);
    CHECK(pipe(fds) == 0 && ep >= 0);
    watch(ep, fds[0], EPOLLIN);
    for (int how = 0; how < HOWS; how++) {
        int status, asleep[2];
        CHECK(pipe(asleep) == 0);
        pid_t pid = fork();
        CHECK(pid >= 0);
        if (pid == 0) {
            struct sleeper s;
            begin_sleep(&s, how, how == EPOLL ? ep : fds[0], POLLIN, -1);
            tell_asleep(asleep);
            end_sleep(&s, NULL);
            _exit(3);
        }
        wait_until_asleep(asleep);
        CHECK(kill(pid, SIGTERM) == 0);
        CHECK(waitpid(pid, &status, 0) == pid && WIFSIGNALED(status) && WTERMSIG(status) == SIGTERM);
    }
    CHECK(close(ep) == 0 && close(fds[0]) == 0 && close(fds[1]) == 0);
}

static void timeouts(void)
{
    struct sleeper s;
    int fds[2], ep = epoll_create1(0);
    CHECK(pipe(fds) == 0 && ep >= 0);
    watch(ep, fds[0], EPOLLIN);
    CHECK(poll(NULL, 0, 0) == 0);
    double start = now_ms();
    CHECK(poll(NULL, 0, 60) == 0);
    CHECK(now_ms() - start >= 59);
    for (int how = 0; how < HOWS; how++) {
        int fd = how == EPOLL ? ep : fds[0];
        begin_sleep(&s, how, fd, POLLIN, 120);
        end_sleep(&s, NULL);
        CHECK(s.n == 0 && s.revents == 0 && s.took >= 119);
        /* Woken in time. */
        char c;
        begin_sleep(&s, how, fd, POLLIN, 60000);
        CHECK(write(fds[1], "x", 1) == 1);
        end_sleep(&s, NULL);
        CHECK(s.n == 1 && s.revents == POLLIN && s.took < 30000);
        CHECK(read(fds[0], &c, 1) == 1);
    }

    /* A descriptor that needs the host joins the set while the wait sleeps:
     * the wait goes on elsewhere, and keeps its deadline. */
    int network = socket(AF_INET, SOCK_DGRAM, 0);
    CHECK(network >= 0);
    begin_sleep(&s, EPOLL, ep, 0, 1500);
    sleep_ms(700);
    watch(ep, network, EPOLLIN);
    end_sleep(&s, NULL);
    CHECK(s.n == 0 && s.took >= 1499 && s.took < 2100);
    CHECK(close(network) == 0);

    /* So does one whose process stops and continues meanwhile. */
    for (int how = 0; how < HOWS; how++) {
        int status, asleep[2];
        CHECK(pipe(asleep) == 0);
        pid_t pid = fork();
        CHECK(pid >= 0);
        if (pid == 0) {
            begin_sleep(&s, how, how == EPOLL ? ep : fds[0], POLLIN, 1500);
            tell_asleep(asleep);
            end_sleep(&s, NULL);
            _exit(s.n == 0 && s.took >= 1499 && s.took < 2100 ? 0 : 3);
        }
        wait_until_asleep(asleep);
        CHECK(kill(pid, SIGSTOP) == 0);
        CHECK(waitpid(pid, &status, WUNTRACED) == pid && WIFSTOPPED(status));
        sleep_ms(200);
        CHECK(kill(pid, SIGCONT) == 0);
        reap(pid);
    }
    CHECK(close(ep) == 0 && close(fds[0]) == 0 && close(fds[1]) == 0);
}

static void what_wakes(void)
{
    struct sleeper s;
    struct epoll_event event;
    char block[4096] = { 0 };
    int fds[2], ep = epoll_create1(0);
    CHECK(ep >= 0);

    /* Room in a full socket. */
    CHECK(socketpair(AF_UNIX, SOCK_STREAM, 0, fds) == 0);
    while (send(fds[0], block, sizeof block, MSG_DONTWAIT) > 0) {}
    CHECK(errno == EAGAIN);
    begin_sleep(&s, POLL, fds[0], POLLOUT, -1);
    CHECK(recv(fds[1], block, sizeof block, 0) > 0);
    end_sleep(&s, NULL);
    CHECK(s.n == 1 && s.revents == POLLOUT);

    /* The peer's close. */
    begin_sleep(&s, POLL, fds[0], POLLIN | POLLRDHUP, -1);
    CHECK(close(fds[1]) == 0);
    end_sleep(&s, NULL);
    CHECK(s.n == 1 && (s.revents & (POLLIN | POLLHUP)) == (POLLIN | POLLHUP));
    CHECK(close(fds[0]) == 0);

    /* A connection to a listening socket, for poll and epoll_wait. */
    struct sockaddr_un name = { .sun_family = AF_UNIX, .sun_path = "/tmp/direct-poll-listener" };
    int listener = socket(AF_UNIX, SOCK_STREAM, 0);
    unlink(name.sun_path);
    CHECK(listener >= 0 && bind(listener, (struct sockaddr *)&name, sizeof name) == 0 && listen(listener, 4) == 0);
    watch(ep, listener, EPOLLIN);
    for (int how = 0; how < HOWS; how++) {
        begin_sleep(&s, how, how == EPOLL ? ep : listener, POLLIN, -1);
        int client = socket(AF_UNIX, SOCK_STREAM, 0);
        CHECK(client >= 0 && connect(client, (struct sockaddr *)&name, sizeof name) == 0);
        end_sleep(&s, NULL);
        CHECK(s.n == 1 && s.revents == POLLIN);
        int server = accept(listener, NULL, NULL);
        CHECK(server >= 0 && close(server) == 0 && close(client) == 0);
    }
    CHECK(close(listener) == 0 && unlink(name.sun_path) == 0);

    /* The same for a TCP listener, then bytes on the connection. */
    struct sockaddr_in local = { .sin_family = AF_INET, .sin_addr.s_addr = htonl(INADDR_LOOPBACK) };
    socklen_t len = sizeof local;
    listener = socket(AF_INET, SOCK_STREAM, 0);
    CHECK(listener >= 0 && bind(listener, (struct sockaddr *)&local, len) == 0 && listen(listener, 4) == 0);
    CHECK(getsockname(listener, (struct sockaddr *)&local, &len) == 0);
    watch(ep, listener, EPOLLIN);
    for (int how = 0; how < HOWS; how++) {
        begin_sleep(&s, how, how == EPOLL ? ep : listener, POLLIN, -1);
        int client = socket(AF_INET, SOCK_STREAM, 0);
        CHECK(client >= 0 && connect(client, (struct sockaddr *)&local, sizeof local) == 0);
        end_sleep(&s, NULL);
        CHECK(s.n == 1 && s.revents == POLLIN);
        int server = accept(listener, NULL, NULL);
        CHECK(server >= 0);
        if (how == EPOLL) watch(ep, server, EPOLLIN);
        begin_sleep(&s, how, how == EPOLL ? ep : server, POLLIN, -1);
        CHECK(send(client, "t", 1, 0) == 1);
        end_sleep(&s, NULL);
        CHECK(s.n == 1 && s.revents == POLLIN);
        CHECK(close(server) == 0 && close(client) == 0);
    }
    CHECK(close(listener) == 0);

    /* Another thread adds a descriptor that is ready, to an empty set. */
    CHECK(pipe(fds) == 0 && write(fds[1], "x", 1) == 1);
    begin_sleep(&s, EPOLL, ep, 0, -1);
    watch(ep, fds[0], EPOLLIN | EPOLLONESHOT);
    end_sleep(&s, NULL);
    CHECK(s.n == 1 && s.revents == EPOLLIN);
    /* A one-shot registration is spent until it is armed again. */
    CHECK(epoll_wait(ep, &event, 1, 0) == 0);
    begin_sleep(&s, EPOLL, ep, 0, -1);
    event = (struct epoll_event){ .events = EPOLLIN | EPOLLET };
    CHECK(epoll_ctl(ep, EPOLL_CTL_MOD, fds[0], &event) == 0);
    end_sleep(&s, NULL);
    CHECK(s.n == 1 && s.revents == EPOLLIN);
    /* Edge-triggered: only a new write is reported. */
    CHECK(epoll_wait(ep, &event, 1, 0) == 0);
    begin_sleep(&s, EPOLL, ep, 0, -1);
    CHECK(write(fds[1], "y", 1) == 1);
    end_sleep(&s, NULL);
    CHECK(s.n == 1 && s.revents == EPOLLIN);

    /* Another thread closes the epoll descriptor and reuses its number: the
     * wait keeps the instance it named. */
    int same = dup(ep), other = epoll_create1(0);
    CHECK(same >= 0 && other >= 0);
    begin_sleep(&s, EPOLL, ep, 0, -1);
    CHECK(dup2(other, ep) == ep);
    CHECK(write(fds[1], "z", 1) == 1);
    end_sleep(&s, NULL);
    CHECK(s.n == 1 && s.revents == EPOLLIN);
    CHECK(close(ep) == 0 && close(same) == 0 && close(other) == 0);

    /* poll names its descriptors by number, so it sees one closed. */
    begin_sleep(&s, POLL, fds[0], POLLPRI, -1);
    CHECK(close(fds[0]) == 0);
    end_sleep(&s, NULL);
    CHECK(s.n == 1 && s.revents == POLLNVAL);
    CHECK(close(fds[1]) == 0);

    /* So does select, which fails. */
    CHECK(pipe(fds) == 0);
    begin_sleep(&s, SELECT, fds[0], POLLIN, -1);
    CHECK(close(fds[0]) == 0);
    end_sleep(&s, NULL);
    CHECK(s.n == -1 && s.error == EBADF);
    CHECK(close(fds[1]) == 0);
}

/* What only select does: it changes the caller's sets, and counts bits. */
static void sets(void)
{
    int fds[2];
    fd_set reads, writes, kept;
    struct timeval none = { 0, 0 };
    CHECK(pipe(fds) == 0);
    FD_ZERO(&kept);
    FD_SET(fds[0], &kept);
    FD_SET(fds[1], &kept);
    /* Nothing to read: the read set comes back empty. */
    reads = writes = kept;
    CHECK(select(fds[1] + 1, &reads, NULL, NULL, &none) == 0);
    CHECK(!FD_ISSET(fds[0], &reads) && !FD_ISSET(fds[1], &reads));
    /* Both ends count, each in its own set. */
    CHECK(write(fds[1], "x", 1) == 1);
    reads = kept;
    CHECK(select(fds[1] + 1, &reads, &writes, NULL, &none) == 2);
    CHECK(FD_ISSET(fds[0], &reads) && FD_ISSET(fds[1], &writes) && !FD_ISSET(fds[0], &writes));
    /* Descriptors at or past the count are not looked at, nor changed. */
    reads = kept;
    FD_SET(700, &reads);
    CHECK(select(fds[0] + 1, &reads, NULL, NULL, &none) == 1);
    CHECK(FD_ISSET(fds[0], &reads) && FD_ISSET(700, &reads));
    /* A closed descriptor is an error, which leaves the sets alone. */
    reads = kept;
    FD_SET(700, &reads);
    CHECK(select(701, &reads, NULL, NULL, &none) == -1 && errno == EBADF);
    CHECK(FD_ISSET(fds[0], &reads) && FD_ISSET(fds[1], &reads) && FD_ISSET(700, &reads));
    /* No descriptors at all: a sleep. */
    struct timeval limit = { 0, 60000 };
    double start = now_ms();
    CHECK(select(0, NULL, NULL, NULL, &limit) == 0 && now_ms() - start >= 59);
    CHECK(select(-1, NULL, NULL, NULL, &none) == -1 && errno == EINVAL);
    /* A set larger than fd_set, as programs with many descriptors build. */
    static unsigned long wide[40000 / 32];
    wide[fds[0] / 32] = 1ul << fds[0] % 32;
    CHECK(select(9000, (fd_set *)wide, NULL, NULL, &none) == 1 && wide[fds[0] / 32] == 1ul << fds[0] % 32);
    CHECK(select(40000, (fd_set *)wide, NULL, NULL, &none) == 1 && wide[fds[0] / 32] == 1ul << fds[0] % 32);
    CHECK(close(fds[0]) == 0 && close(fds[1]) == 0);
}

/* One descriptor that needs the host sends the whole call to the channel. */
static void with_the_host(void)
{
    struct epoll_event event;
    int fds[2], ep = epoll_create1(0);
    int network = socket(AF_INET, SOCK_DGRAM, 0);
    struct sockaddr_in any = { .sin_family = AF_INET, .sin_addr.s_addr = htonl(INADDR_LOOPBACK) };
    socklen_t len = sizeof any;
    CHECK(pipe(fds) == 0 && ep >= 0 && network >= 0);
    CHECK(bind(network, (struct sockaddr *)&any, sizeof any) == 0);
    CHECK(getsockname(network, (struct sockaddr *)&any, &len) == 0);
    struct pollfd set[2] = { { fds[0], POLLIN, 0 }, { network, POLLIN, 0 } };
    watch(ep, fds[0], EPOLLIN);
    watch(ep, network, EPOLLIN);
    CHECK(poll(set, 2, 0) == 0 && epoll_wait(ep, &event, 1, 0) == 0);
    int client = socket(AF_INET, SOCK_DGRAM, 0);
    CHECK(client >= 0 && sendto(client, "d", 1, 0, (struct sockaddr *)&any, sizeof any) == 1);
    CHECK(poll(set, 2, -1) == 1 && set[0].revents == 0 && set[1].revents == POLLIN);
    CHECK(epoll_wait(ep, &event, 1, -1) == 1 && event.data.fd == network);
    fd_set reads;
    FD_ZERO(&reads);
    FD_SET(fds[0], &reads);
    FD_SET(network, &reads);
    CHECK(select((network > fds[0] ? network : fds[0]) + 1, &reads, NULL, NULL, NULL) == 1 && FD_ISSET(network, &reads));
    CHECK(close(client) == 0 && close(network) == 0);
    CHECK(close(ep) == 0 && close(fds[0]) == 0 && close(fds[1]) == 0);
}

int main(int argc, char **argv)
{
    mixed = argc > 1 && strcmp(argv[1], "mixed") == 0;
    lockstep();
    signals_and_cancel();
    killed_while_asleep();
    timeouts();
    what_wakes();
    sets();
    with_the_host();
    printf("ok\n");
    return 0;
}
