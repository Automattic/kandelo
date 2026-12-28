/*
 * A call that has to wait does so in the kernel, whatever it waits for, and
 * goes on when that changes. No timer looks again, so a case hangs if the
 * kernel does not notice the change it is about.
 *
 * Each case blocks a thread in one call. Another thread makes the one change
 * that lets it go on, and then stays quiet. Arguments select cases by the
 * start of their names; without any, all run.
 */
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/eventfd.h>
#include <sys/ioctl.h>
#include <sys/signalfd.h>
#include <sys/socket.h>
#include <sys/soundcard.h>
#include <sys/timerfd.h>
#include <sys/uio.h>
#include <sys/un.h>
#include <sys/wait.h>
#include <termios.h>
#include <time.h>
#include <unistd.h>

static const char *current;

#define CHECK(condition) do { if (!(condition)) { \
    printf("FAIL %s: %s (errno %d)\n", current, #condition, errno); fflush(stdout); _exit(1); } } while (0)

static long long now_ms(void) {
    struct timespec now;
    clock_gettime(CLOCK_MONOTONIC, &now);
    return (long long)now.tv_sec * 1000 + now.tv_nsec / 1000000;
}

/* A call made by another thread, and what it returned. */
struct call {
    ssize_t (*make)(struct call *);
    int fd;
    char data[256];
    struct sockaddr_storage from;
    socklen_t from_length;
    ssize_t result;
    int error;
    long long took;
    pthread_t thread;
};

static void *make_call(void *argument) {
    struct call *call = argument;
    long long start = now_ms();
    call->result = call->make(call);
    call->error = errno;
    call->took = now_ms() - start;
    return NULL;
}

static void start(struct call *call, int fd, ssize_t (*make)(struct call *)) {
    memset(call, 0, sizeof *call);
    call->fd = fd;
    call->make = make;
    CHECK(pthread_create(&call->thread, NULL, make_call, call) == 0);
    /* Long enough for it to block. If it had not, the case would test less,
     * but not fail. */
    usleep(40000);
}

static void finish(struct call *call) {
    CHECK(pthread_join(call->thread, NULL) == 0);
    errno = call->error;
}

static ssize_t call_read(struct call *c) { return read(c->fd, c->data, sizeof c->data); }
static ssize_t call_recv(struct call *c) { return recv(c->fd, c->data, sizeof c->data, 0); }
static ssize_t call_recvfrom(struct call *c) {
    c->from_length = sizeof c->from;
    return recvfrom(c->fd, c->data, sizeof c->data, 0, (struct sockaddr *)&c->from, &c->from_length);
}
static ssize_t call_readv(struct call *c) {
    struct iovec parts[2] = { { c->data, 2 }, { c->data + 100, 100 } };
    return readv(c->fd, parts, 2);
}
static ssize_t call_recvmsg(struct call *c) {
    struct iovec part = { c->data, sizeof c->data };
    struct msghdr message = { .msg_name = &c->from, .msg_namelen = sizeof c->from, .msg_iov = &part, .msg_iovlen = 1 };
    ssize_t result = recvmsg(c->fd, &message, 0);
    c->from_length = message.msg_namelen;
    return result;
}

static int udp_socket(struct sockaddr_in *address) {
    int fd = socket(AF_INET, SOCK_DGRAM, 0);
    socklen_t length = sizeof *address;
    memset(address, 0, sizeof *address);
    address->sin_family = AF_INET;
    address->sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    CHECK(fd >= 0 && bind(fd, (struct sockaddr *)address, sizeof *address) == 0);
    CHECK(getsockname(fd, (struct sockaddr *)address, &length) == 0);
    return fd;
}

static void udp(ssize_t (*make)(struct call *), int named) {
    struct sockaddr_in here, there;
    int receiver = udp_socket(&here), sender = udp_socket(&there);
    struct call call;
    start(&call, receiver, make);
    CHECK(sendto(sender, "datagram", 8, 0, (struct sockaddr *)&here, sizeof here) == 8);
    finish(&call);
    CHECK(call.result == 8 && memcmp(call.data, "datagram", 8) == 0);
    if (named) {
        struct sockaddr_in *from = (struct sockaddr_in *)&call.from;
        CHECK(call.from_length == sizeof *from && from->sin_port == there.sin_port);
    }
    close(receiver);
    close(sender);
}
static void udp_read(void) { udp(call_read, 0); }
static void udp_recv(void) { udp(call_recv, 0); }
static void udp_recvfrom(void) { udp(call_recvfrom, 1); }
static void udp_recvmsg(void) { udp(call_recvmsg, 1); }

static socklen_t loopback(struct sockaddr_storage *address, int six, in_port_t port) {
    memset(address, 0, sizeof *address);
    if (six) {
        struct sockaddr_in6 *in6 = (struct sockaddr_in6 *)address;
        in6->sin6_family = AF_INET6;
        in6->sin6_addr = in6addr_loopback;
        in6->sin6_port = port;
        return sizeof *in6;
    }
    struct sockaddr_in *in = (struct sockaddr_in *)address;
    in->sin_family = AF_INET;
    in->sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    in->sin_port = port;
    return sizeof *in;
}

static ssize_t send_by(int how, int fd) {
    struct iovec part = { "far", 3 };
    struct msghdr message = { .msg_iov = &part, .msg_iovlen = 1 };
    return how == 0 ? write(fd, "far", 3) : how == 1 ? send(fd, "far", 3, 0) : sendmsg(fd, &message, 0);
}

/* A datagram from another process, over either protocol, sent and awaited by
 * each kind of call. */
static void udp_between_processes(void) {
    ssize_t (*const receive[])(struct call *) = { call_read, call_recvfrom, call_recvmsg };
    for (int six = 0; six < 2; six++) for (int how = 0; how < 3; how++) {
        struct sockaddr_storage address;
        socklen_t length = loopback(&address, six, 0);
        struct call call;
        int go[2], status, receiver = socket(six ? AF_INET6 : AF_INET, SOCK_DGRAM, 0);
        CHECK(pipe(go) == 0 && receiver >= 0 && bind(receiver, (struct sockaddr *)&address, length) == 0);
        CHECK(getsockname(receiver, (struct sockaddr *)&address, &length) == 0);
        pid_t child = fork();
        CHECK(child >= 0);
        if (child == 0) {
            char ready;
            int sender = socket(six ? AF_INET6 : AF_INET, SOCK_DGRAM, 0);
            close(receiver);
            _exit(connect(sender, (struct sockaddr *)&address, length) == 0
                && read(go[0], &ready, 1) == 1 && send_by(how, sender) == 3 ? 0 : 1);
        }
        start(&call, receiver, receive[how]);
        CHECK(write(go[1], "x", 1) == 1);
        finish(&call);
        CHECK(call.result == 3 && memcmp(call.data, "far", 3) == 0);
        CHECK(waitpid(child, &status, 0) == child && status == 0);
        close(receiver);
        close(go[0]);
        close(go[1]);
    }
}

/* Two processes wait on one socket. Each datagram ends one of the waits. */
static void udp_shared(void) {
    struct sockaddr_in here, there;
    int receiver = udp_socket(&here), sender = udp_socket(&there), status, first, second;
    pid_t children[2];
    for (int i = 0; i < 2; i++) {
        children[i] = fork();
        CHECK(children[i] >= 0);
        if (children[i] == 0) {
            char data[8];
            _exit(recv(receiver, data, sizeof data, 0) == 1 ? data[0] : 1);
        }
    }
    usleep(60000);
    CHECK(sendto(sender, "a", 1, 0, (struct sockaddr *)&here, sizeof here) == 1);
    CHECK((first = wait(&status)) > 0 && WIFEXITED(status) && WEXITSTATUS(status) == 'a');
    usleep(20000);
    CHECK(waitpid(-1, &status, WNOHANG) == 0);
    CHECK(sendto(sender, "b", 1, 0, (struct sockaddr *)&here, sizeof here) == 1);
    CHECK((second = wait(&status)) > 0 && second != first && WEXITSTATUS(status) == 'b');
    close(receiver);
    close(sender);
}

/* A peer that closes with no time to linger resets the connection, also for
 * who waits on it. */
static void peer_resets(void) {
    struct sockaddr_storage storage;
    struct linger at_once = { 1, 0 };
    struct call call;
    int server = socket(AF_INET, SOCK_STREAM, 0), client = socket(AF_INET, SOCK_STREAM, 0);
    socklen_t length = loopback(&storage, 0, 0);
    CHECK(bind(server, (struct sockaddr *)&storage, length) == 0 && listen(server, 1) == 0);
    CHECK(getsockname(server, (struct sockaddr *)&storage, &length) == 0);
    CHECK(connect(client, (struct sockaddr *)&storage, length) == 0);
    int accepted = accept(server, NULL, NULL);
    CHECK(accepted >= 0 && setsockopt(client, SOL_SOCKET, SO_LINGER, &at_once, sizeof at_once) == 0);
    start(&call, accepted, call_read);
    close(client);
    finish(&call);
    CHECK(call.result == -1 && call.error == ECONNRESET);
    close(accepted);
    close(server);
}

static void unix_datagram(void) {
    int pair[2];
    struct call call;
    CHECK(socketpair(AF_UNIX, SOCK_DGRAM, 0, pair) == 0);
    start(&call, pair[0], call_recv);
    CHECK(send(pair[1], "unix", 4, 0) == 4);
    finish(&call);
    CHECK(call.result == 4 && memcmp(call.data, "unix", 4) == 0);
    close(pair[0]);
    close(pair[1]);
}

static ssize_t call_send(struct call *c) { return send(c->fd, "last", 4, 0); }
static ssize_t call_sendmsg(struct call *c) {
    struct iovec part = { "last", 4 };
    struct msghdr message = { .msg_iov = &part, .msg_iovlen = 1 };
    return sendmsg(c->fd, &message, 0);
}

static void unix_full(ssize_t (*make)(struct call *)) {
    int pair[2], sent = 0;
    char data[16];
    struct call call;
    CHECK(socketpair(AF_UNIX, SOCK_DGRAM, 0, pair) == 0);
    while (send(pair[1], "fill", 4, MSG_DONTWAIT) == 4) sent++;
    CHECK(errno == EAGAIN && sent > 0);
    start(&call, pair[1], make);
    CHECK(recv(pair[0], data, sizeof data, 0) == 4);
    finish(&call);
    CHECK(call.result == 4);
    while (--sent > 0) CHECK(recv(pair[0], data, sizeof data, MSG_DONTWAIT) == 4);
    CHECK(recv(pair[0], data, sizeof data, MSG_DONTWAIT) == 4 && memcmp(data, "last", 4) == 0);
    close(pair[0]);
    close(pair[1]);
}
static void unix_send(void) { unix_full(call_send); }
static void unix_sendmsg(void) { unix_full(call_sendmsg); }

/* The bytes a call sends are those it was given, not those that are there when
 * there is room for them. */
static struct sockaddr_un place;
static char changing[8];
static ssize_t call_sendto(struct call *c) {
    return sendto(c->fd, changing, 4, 0, (struct sockaddr *)&place, sizeof place);
}
static void sendto_keeps_its_data(void) {
    int receiver = socket(AF_UNIX, SOCK_DGRAM, 0), sender = socket(AF_UNIX, SOCK_DGRAM, 0), sent = 0;
    char data[16];
    struct call call;
    memset(&place, 0, sizeof place);
    place.sun_family = AF_UNIX;
    strcpy(place.sun_path, "/tmp/blocked-calls.sock");
    unlink(place.sun_path);
    CHECK(bind(receiver, (struct sockaddr *)&place, sizeof place) == 0);
    memcpy(changing, "fill", 4);
    while (sendto(sender, changing, 4, MSG_DONTWAIT, (struct sockaddr *)&place, sizeof place) == 4) sent++;
    CHECK(errno == EAGAIN && sent > 0);
    memcpy(changing, "then", 4);
    start(&call, sender, call_sendto);
    memcpy(changing, "late", 4);
    place.sun_path[5] = 'x';
    CHECK(recv(receiver, data, sizeof data, 0) == 4);
    finish(&call);
    CHECK(call.result == 4);
    while (--sent > 0) CHECK(recv(receiver, data, sizeof data, MSG_DONTWAIT) == 4);
    CHECK(recv(receiver, data, sizeof data, MSG_DONTWAIT) == 4 && memcmp(data, "then", 4) == 0);
    unlink("/tmp/blocked-calls.sock");
    close(receiver);
    close(sender);
}

static void vectors(void) {
    int ends[2];
    struct call call;
    struct iovec parts[2] = { { "ab", 2 }, { "cde", 3 } };
    CHECK(pipe(ends) == 0);
    start(&call, ends[0], call_readv);
    CHECK(writev(ends[1], parts, 2) == 5);
    finish(&call);
    CHECK(call.result == 5 && memcmp(call.data, "ab", 2) == 0 && memcmp(call.data + 100, "cde", 3) == 0);
    close(ends[0]);
    close(ends[1]);
}

static ssize_t call_writev(struct call *c) {
    struct iovec parts[2] = { { "la", 2 }, { "st", 2 } };
    return writev(c->fd, parts, 2);
}
static void vector_write(void) {
    static char page[4096];
    int ends[2];
    long filled = 0;
    ssize_t n;
    struct call call;
    CHECK(pipe2(ends, O_NONBLOCK) == 0);
    while ((n = write(ends[1], page, sizeof page)) > 0) filled += n;
    CHECK(fcntl(ends[1], F_SETFL, 0) == 0);
    start(&call, ends[1], call_writev);
    CHECK(read(ends[0], page, sizeof page) == sizeof page);
    finish(&call);
    CHECK(call.result == 4);
    for (filled -= sizeof page; filled > 0; filled -= n) CHECK((n = read(ends[0], page, filled < 4096 ? filled : 4096)) > 0);
    CHECK(read(ends[0], page, 16) == 4 && memcmp(page, "last", 4) == 0);
    close(ends[0]);
    close(ends[1]);
}

static void stream_message(void) {
    int pair[2];
    struct call call;
    struct iovec part = { "stream", 6 };
    struct msghdr message = { .msg_iov = &part, .msg_iovlen = 1 };
    CHECK(socketpair(AF_UNIX, SOCK_STREAM, 0, pair) == 0);
    start(&call, pair[0], call_recvmsg);
    CHECK(sendmsg(pair[1], &message, 0) == 6);
    finish(&call);
    CHECK(call.result == 6 && memcmp(call.data, "stream", 6) == 0);
    start(&call, pair[0], call_recvmsg);
    close(pair[1]);
    finish(&call);
    CHECK(call.result == 0);
    close(pair[0]);
}

static void event_read(void) {
    int fd = eventfd(0, 0);
    uint64_t count = 7;
    struct call call;
    CHECK(fd >= 0);
    start(&call, fd, call_read);
    CHECK(write(fd, &count, 8) == 8);
    finish(&call);
    memcpy(&count, call.data, 8);
    CHECK(call.result == 8 && count == 7);
    close(fd);
}

static ssize_t call_count(struct call *c) { uint64_t one = 1; return write(c->fd, &one, 8); }
static void event_write(void) {
    int fd = eventfd(0, 0);
    uint64_t count = UINT64_MAX - 1;
    struct call call;
    CHECK(fd >= 0 && write(fd, &count, 8) == 8);
    start(&call, fd, call_count);
    CHECK(read(fd, &count, 8) == 8);
    finish(&call);
    CHECK(call.result == 8);
    close(fd);
}

static void timer(void) {
    int fd = timerfd_create(CLOCK_MONOTONIC, 0);
    struct itimerspec soon = { .it_value = { 0, 90000000 } };
    uint64_t count;
    struct call call;
    CHECK(fd >= 0 && timerfd_settime(fd, 0, &soon, NULL) == 0);
    start(&call, fd, call_read);
    finish(&call);
    memcpy(&count, call.data, 8);
    CHECK(call.result == 8 && count == 1);
    close(fd);
}

static void signals(void) {
    sigset_t set, old;
    struct signalfd_siginfo info;
    struct call call;
    sigemptyset(&set);
    sigaddset(&set, SIGUSR2);
    CHECK(pthread_sigmask(SIG_BLOCK, &set, &old) == 0);
    int fd = signalfd(-1, &set, 0);
    CHECK(fd >= 0);
    start(&call, fd, call_read);
    CHECK(kill(getpid(), SIGUSR2) == 0);
    finish(&call);
    memcpy(&info, call.data, sizeof info);
    CHECK(call.result == sizeof info && info.ssi_signo == SIGUSR2);
    close(fd);
    CHECK(pthread_sigmask(SIG_SETMASK, &old, NULL) == 0);
}

static void terminal(void) {
    char name[64];
    struct termios raw;
    struct call call;
    int master = posix_openpt(O_RDWR | O_NOCTTY);
    CHECK(master >= 0 && grantpt(master) == 0 && unlockpt(master) == 0);
    CHECK(ptsname_r(master, name, sizeof name) == 0);
    int slave = open(name, O_RDWR | O_NOCTTY);
    CHECK(slave >= 0 && tcgetattr(slave, &raw) == 0);
    raw.c_lflag &= ~(ICANON | ECHO);
    raw.c_oflag &= ~OPOST;
    CHECK(tcsetattr(slave, TCSANOW, &raw) == 0);
    start(&call, slave, call_read);
    CHECK(write(master, "in", 2) == 2);
    finish(&call);
    CHECK(call.result == 2 && memcmp(call.data, "in", 2) == 0);
    start(&call, master, call_read);
    CHECK(write(slave, "out", 3) == 3);
    finish(&call);
    CHECK(call.result == 3 && memcmp(call.data, "out", 3) == 0);
    close(slave);
    close(master);
}

static void socket_timeout(void) {
    int pair[2];
    struct timeval limit = { 0, 80000 };
    struct call call;
    CHECK(socketpair(AF_UNIX, SOCK_DGRAM, 0, pair) == 0);
    CHECK(setsockopt(pair[0], SOL_SOCKET, SO_RCVTIMEO, &limit, sizeof limit) == 0);
    start(&call, pair[0], call_recvfrom);
    finish(&call);
    CHECK(call.result == -1 && call.error == EAGAIN && call.took >= 75 && call.took < 2000);
    close(pair[0]);
    close(pair[1]);
}

static volatile sig_atomic_t caught;
static void on_signal(int number) { (void)number; caught++; }

static void interrupted(int flags) {
    int pair[2];
    struct sigaction action = { .sa_handler = on_signal, .sa_flags = flags }, old;
    struct call call;
    CHECK(socketpair(AF_UNIX, SOCK_DGRAM, 0, pair) == 0);
    CHECK(sigaction(SIGUSR1, &action, &old) == 0);
    caught = 0;
    start(&call, pair[0], call_recvfrom);
    CHECK(pthread_kill(call.thread, SIGUSR1) == 0);
    if (flags & SA_RESTART) {
        usleep(40000);
        CHECK(send(pair[1], "again", 5, 0) == 5);
        finish(&call);
        CHECK(call.result == 5 && caught == 1);
    } else {
        finish(&call);
        CHECK(call.result == -1 && call.error == EINTR && caught == 1);
    }
    CHECK(sigaction(SIGUSR1, &old, NULL) == 0);
    close(pair[0]);
    close(pair[1]);
}
static void signal_ends(void) { interrupted(0); }
static void signal_restarts(void) { interrupted(SA_RESTART); }

static void cancelled(void) {
    int pair[2];
    struct call call;
    void *result;
    CHECK(socketpair(AF_UNIX, SOCK_DGRAM, 0, pair) == 0);
    start(&call, pair[0], call_recvfrom);
    CHECK(pthread_cancel(call.thread) == 0);
    CHECK(pthread_join(call.thread, &result) == 0 && result == PTHREAD_CANCELED);
    close(pair[0]);
    close(pair[1]);
}

/* Sound that is not to wait says so by itself, not by the descriptor's flags. */
static void sound(void) {
    static char silence[4096];
    int fd = open("/dev/dsp", O_WRONLY);
    ssize_t count;
    CHECK(fd >= 0 && ioctl(fd, SNDCTL_DSP_NONBLOCK, 0) == 0);
    while ((count = write(fd, silence, sizeof silence)) > 0) {}
    CHECK(count == -1 && errno == EAGAIN);
    close(fd);
}

/* What arrives while a process is stopped is not lost to it. */
static void stopped(void) {
    int ends[2], status;
    CHECK(pipe(ends) == 0);
    pid_t child = fork();
    CHECK(child >= 0);
    if (child == 0) {
        char data[8];
        _exit(read(ends[0], data, sizeof data) == 4 ? 0 : 1);
    }
    usleep(40000);
    CHECK(kill(child, SIGSTOP) == 0);
    CHECK(waitpid(child, &status, WUNTRACED) == child && WIFSTOPPED(status));
    CHECK(write(ends[1], "data", 4) == 4);
    usleep(20000);
    CHECK(kill(child, SIGCONT) == 0);
    CHECK(waitpid(child, &status, 0) == child && WIFEXITED(status) && WEXITSTATUS(status) == 0);
    close(ends[0]);
    close(ends[1]);
}

static const struct { const char *name; void (*run)(void); } cases[] = {
    { "transfer-udp-read", udp_read },
    { "transfer-udp-recv", udp_recv },
    { "transfer-udp-recvfrom", udp_recvfrom },
    { "transfer-udp-recvmsg", udp_recvmsg },
    { "transfer-udp-processes", udp_between_processes },
    { "transfer-udp-shared", udp_shared },
    { "transfer-reset", peer_resets },
    { "transfer-unix-datagram", unix_datagram },
    { "transfer-unix-send", unix_send },
    { "transfer-unix-sendmsg", unix_sendmsg },
    { "transfer-sendto-data", sendto_keeps_its_data },
    { "transfer-readv", vectors },
    { "transfer-writev", vector_write },
    { "transfer-stream-message", stream_message },
    { "transfer-eventfd-read", event_read },
    { "transfer-eventfd-write", event_write },
    { "transfer-timerfd", timer },
    { "transfer-signalfd", signals },
    { "transfer-terminal", terminal },
    { "transfer-sound", sound },
    { "transfer-timeout", socket_timeout },
    { "transfer-signal", signal_ends },
    { "transfer-restart", signal_restarts },
    { "transfer-cancel", cancelled },
    { "transfer-stopped", stopped },
};

static int selected(const char *name, int argc, char **argv) {
    for (int i = 1; i < argc; i++)
        if (strncmp(name, argv[i], strlen(argv[i])) == 0) return 1;
    return argc < 2;
}

int main(int argc, char **argv) {
    for (size_t i = 0; i < sizeof cases / sizeof *cases; i++) {
        if (!selected(cases[i].name, argc, argv)) continue;
        current = cases[i].name;
        cases[i].run();
        printf("ok %s\n", current);
        fflush(stdout);
    }
    puts("PASS");
    return 0;
}
