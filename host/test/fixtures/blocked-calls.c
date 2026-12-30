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
#include <mqueue.h>
#include <poll.h>
#include <pthread.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/epoll.h>
#include <sys/eventfd.h>
#include <sys/ioctl.h>
#include <sys/ipc.h>
#include <sys/msg.h>
#include <sys/random.h>
#include <sys/sem.h>
#include <sys/select.h>
#include <sys/sendfile.h>
#include <sys/signalfd.h>
#include <sys/socket.h>
#include <sys/soundcard.h>
#include <sys/stat.h>
#include <sys/time.h>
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
    /* WHY: close waits until the sound has been played. WebKit can take the
     * audio clock away from a page, and this case is not about the end. */
    CHECK(ioctl(fd, SNDCTL_DSP_RESET, 0) == 0);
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

/* A blocking write of more than a pipe or stream holds ends once all of it is
 * accepted, or with what was accepted if something else ends it. */
enum { LONG = 300000, QUEUE = 65536 };
static size_t fill(int fd);
static void drain(int fd, size_t total);
static void close_pipes(int first[2], int second[2]);
static unsigned char long_data[LONG];

static ssize_t long_write(struct call *c) { return write(c->fd, long_data, LONG); }
static ssize_t long_writev(struct call *c) {
    struct iovec parts[3] = { { long_data, 70001 }, { NULL, 0 }, { long_data + 70001, LONG - 70001 } };
    return writev(c->fd, parts, 3);
}
static ssize_t long_send(struct call *c) { return send(c->fd, long_data, LONG, 0); }
static ssize_t long_sendto(struct call *c) { return sendto(c->fd, long_data, LONG, MSG_NOSIGNAL, NULL, 0); }
static ssize_t long_sendmsg(struct call *c) {
    struct iovec parts[2] = { { long_data, 1001 }, { long_data + 1001, LONG - 1001 } };
    struct msghdr message = { .msg_iov = parts, .msg_iovlen = 2 };
    return sendmsg(c->fd, &message, 0);
}
static int passed;
static ssize_t long_message(struct call *c) {
    struct iovec part = { long_data, LONG };
    char control[CMSG_SPACE(sizeof(int))] = { 0 };
    struct msghdr message = { .msg_iov = &part, .msg_iovlen = 1, .msg_control = control, .msg_controllen = sizeof control };
    struct cmsghdr *header = CMSG_FIRSTHDR(&message);
    header->cmsg_level = SOL_SOCKET;
    header->cmsg_type = SCM_RIGHTS;
    header->cmsg_len = CMSG_LEN(sizeof(int));
    memcpy(CMSG_DATA(header), &passed, sizeof passed);
    return sendmsg(c->fd, &message, 0);
}

static void fill_long_data(void) {
    for (int i = 0; i < LONG; i++) long_data[i] = i % 251;
}

/* Read from `fd` what follows the first `at` bytes, up to `end` of them. */
static void read_long(int fd, int at, int end) {
    static unsigned char data[50000];
    while (at < end) {
        ssize_t count = read(fd, data, end - at < (int)sizeof data ? end - at : (int)sizeof data);
        CHECK(count > 0);
        for (int i = 0; i < count; i++) CHECK(data[i] == (at + i) % 251);
        at += count;
    }
}

static void long_goes(int writer, int reader, ssize_t (*make)(struct call *)) {
    struct call call;
    start(&call, writer, make);
    read_long(reader, 0, 1);
    usleep(5000);
    read_long(reader, 1, LONG);
    finish(&call);
    CHECK(call.result == LONG);
    CHECK(fcntl(reader, F_SETFL, O_NONBLOCK) == 0 && read(reader, call.data, 1) == -1 && errno == EAGAIN);
    close(writer);
    close(reader);
}

static void long_pipes(void) {
    int ends[2];
    fill_long_data();
    CHECK(pipe(ends) == 0);
    long_goes(ends[1], ends[0], long_write);
    CHECK(pipe(ends) == 0);
    long_goes(ends[1], ends[0], long_writev);
    unlink("/tmp/blocked-calls.fifo");
    CHECK(mkfifo("/tmp/blocked-calls.fifo", 0600) == 0);
    int both = open("/tmp/blocked-calls.fifo", O_RDWR), reader = open("/tmp/blocked-calls.fifo", O_RDONLY);
    CHECK(both >= 0 && reader >= 0 && unlink("/tmp/blocked-calls.fifo") == 0);
    long_goes(both, reader, long_write);
}

static int listener(struct sockaddr_in *address);

static void long_streams(void) {
    static ssize_t (*const makes[])(struct call *) = { long_write, long_writev, long_send, long_sendto, long_sendmsg };
    fill_long_data();
    for (size_t i = 0; i < sizeof makes / sizeof *makes; i++) {
        int pair[2];
        struct sockaddr_in address;
        CHECK(socketpair(AF_UNIX, SOCK_STREAM, 0, pair) == 0);
        long_goes(pair[0], pair[1], makes[i]);
        int listening = listener(&address), client = socket(AF_INET, SOCK_STREAM, 0);
        CHECK(connect(client, (struct sockaddr *)&address, sizeof address) == 0);
        int accepted = accept(listening, NULL, NULL);
        CHECK(accepted >= 0);
        long_goes(client, accepted, makes[i]);
        close(listening);
    }
}

/* Descriptors go with the first byte, and only once. */
static void long_descriptors(void) {
    fill_long_data();
    for (int full = 0; full < 2; full++) {
        int pair[2], ends[2], received = -1;
        size_t before = 0;
        struct call call;
        CHECK(socketpair(AF_UNIX, SOCK_STREAM, 0, pair) == 0 && pipe(ends) == 0);
        if (full) before = fill(pair[0]);
        passed = ends[1];
        start(&call, pair[0], long_message);
        drain(pair[1], before);
        unsigned char data[100];
        char control[CMSG_SPACE(sizeof(int))] = { 0 };
        struct iovec part = { data, sizeof data };
        struct msghdr message = { .msg_iov = &part, .msg_iovlen = 1, .msg_control = control, .msg_controllen = sizeof control };
        ssize_t count = recvmsg(pair[1], &message, 0);
        CHECK(count > 0 && data[0] == 0 && CMSG_FIRSTHDR(&message) != NULL);
        memcpy(&received, CMSG_DATA(CMSG_FIRSTHDR(&message)), sizeof received);
        read_long(pair[1], count, LONG);
        finish(&call);
        CHECK(call.result == LONG);
        close(ends[1]);
        CHECK(write(received, "x", 1) == 1);
        close(received);
        CHECK(read(ends[0], data, sizeof data) == 1 && read(ends[0], data, sizeof data) == 0);
        close(ends[0]);
        close(pair[0]);
        close(pair[1]);
    }
}

/* Nobody reads, and a signal comes, with or without SA_RESTART. */
static void long_signal(void) {
    fill_long_data();
    for (int flags = 0; flags <= SA_RESTART; flags += SA_RESTART) {
        int ends[2];
        struct sigaction action = { .sa_handler = on_signal, .sa_flags = flags }, old;
        struct call call;
        CHECK(pipe(ends) == 0 && sigaction(SIGUSR1, &action, &old) == 0);
        caught = 0;
        start(&call, ends[1], long_write);
        CHECK(pthread_kill(call.thread, SIGUSR1) == 0);
        finish(&call);
        CHECK(call.result == QUEUE && caught == 1);
        read_long(ends[0], 0, QUEUE);
        CHECK(sigaction(SIGUSR1, &old, NULL) == 0);
        close(ends[0]);
        close(ends[1]);
    }
}

static void long_closed(void) {
    int ends[2], status;
    struct call call;
    struct sigaction ignore = { .sa_handler = SIG_IGN }, old;
    fill_long_data();
    CHECK(sigaction(SIGPIPE, &ignore, &old) == 0 && pipe(ends) == 0);
    start(&call, ends[1], long_write);
    read_long(ends[0], 0, 1000);
    usleep(20000);
    close(ends[0]);
    finish(&call);
    CHECK(call.result == QUEUE + 1000);
    CHECK(write(ends[1], "x", 1) == -1 && errno == EPIPE);
    close(ends[1]);
    CHECK(sigaction(SIGPIPE, &old, NULL) == 0);
    /* The default action of SIGPIPE, or another signal's, ends the writer. */
    for (int number = SIGPIPE; ; number = SIGKILL) {
        CHECK(pipe(ends) == 0);
        pid_t child = fork();
        CHECK(child >= 0);
        if (child == 0) {
            close(ends[0]);
            _exit(write(ends[1], long_data, LONG) == LONG ? 0 : 1);
        }
        close(ends[1]);
        read_long(ends[0], 0, 1000);
        usleep(20000);
        if (number == SIGPIPE) close(ends[0]);
        else CHECK(kill(child, number) == 0);
        CHECK(waitpid(child, &status, 0) == child && WIFSIGNALED(status) && WTERMSIG(status) == number);
        if (number == SIGKILL) break;
    }
    /* What it wrote before is there, and then the end. */
    read_long(ends[0], 1000, QUEUE + 1000);
    CHECK(read(ends[0], &status, 1) == 0);
    close(ends[0]);
}

static void long_timeout(void) {
    int pair[2];
    struct timeval limit = { 0, 80000 };
    struct call call;
    fill_long_data();
    CHECK(socketpair(AF_UNIX, SOCK_STREAM, 0, pair) == 0);
    CHECK(setsockopt(pair[0], SOL_SOCKET, SO_SNDTIMEO, &limit, sizeof limit) == 0);
    start(&call, pair[0], long_send);
    finish(&call);
    CHECK(call.result == QUEUE && call.took >= 75 && call.took < 2000);
    start(&call, pair[0], long_send);
    finish(&call);
    CHECK(call.result == -1 && call.error == EAGAIN);
    close(pair[0]);
    close(pair[1]);
}

/* A default stop does not end the write, whether or not there is room while
 * the process is stopped. */
static void long_stopped(void) {
    int ends[2], status;
    fill_long_data();
    CHECK(pipe(ends) == 0);
    pid_t child = fork();
    CHECK(child >= 0);
    if (child == 0) _exit(write(ends[1], long_data, LONG) == LONG ? 0 : 1);
    read_long(ends[0], 0, 1000);
    usleep(40000);
    CHECK(kill(child, SIGSTOP) == 0);
    CHECK(waitpid(child, &status, WUNTRACED) == child && WIFSTOPPED(status));
    read_long(ends[0], 1000, 40000);
    usleep(20000);
    CHECK(kill(child, SIGCONT) == 0);
    read_long(ends[0], 40000, LONG);
    CHECK(waitpid(child, &status, 0) == child && WIFEXITED(status) && WEXITSTATUS(status) == 0);
    close(ends[0]);
    close(ends[1]);
}

/* Who does not want to wait gets a part, as before. */
static void long_nonblocking(void) {
    int ends[2], pair[2];
    fill_long_data();
    CHECK(pipe2(ends, O_NONBLOCK) == 0 && socketpair(AF_UNIX, SOCK_STREAM, 0, pair) == 0);
    CHECK(write(ends[1], long_data, LONG) == QUEUE);
    CHECK(write(ends[1], long_data, LONG) == -1 && errno == EAGAIN);
    CHECK(send(pair[0], long_data, LONG, MSG_DONTWAIT) == QUEUE);
    CHECK(send(pair[0], long_data, LONG, MSG_DONTWAIT) == -1 && errno == EAGAIN);
    close_pipes(ends, pair);
}

static ssize_t call_accept(struct call *call) {
    call->from_length = sizeof call->from;
    return accept(call->fd, (struct sockaddr *)&call->from, &call->from_length);
}

static ssize_t call_accept4(struct call *call) {
    return accept4(call->fd, NULL, NULL, SOCK_CLOEXEC);
}

static int listener(struct sockaddr_in *address) {
    socklen_t length = sizeof *address;
    int fd = socket(AF_INET, SOCK_STREAM, 0);
    memset(address, 0, sizeof *address);
    address->sin_family = AF_INET;
    address->sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    CHECK(fd >= 0 && bind(fd, (struct sockaddr *)address, length) == 0);
    CHECK(listen(fd, 4) == 0 && getsockname(fd, (struct sockaddr *)address, &length) == 0);
    return fd;
}

static void accepts(void) {
    struct sockaddr_in address, own;
    socklen_t length = sizeof own;
    struct call call;
    int server = listener(&address), client = socket(AF_INET, SOCK_STREAM, 0);
    start(&call, server, call_accept);
    CHECK(connect(client, (struct sockaddr *)&address, sizeof address) == 0);
    finish(&call);
    CHECK(call.result >= 0 && call.from_length == sizeof own);
    CHECK(getsockname(client, (struct sockaddr *)&own, &length) == 0);
    CHECK(((struct sockaddr_in *)&call.from)->sin_port == own.sin_port);
    close(call.result);
    close(client);
    close(server);
}

/* The connection comes from another process. */
static void accepts_from_process(void) {
    struct sockaddr_in address;
    struct call call;
    int server = listener(&address), status;
    start(&call, server, call_accept4);
    pid_t child = fork();
    CHECK(child >= 0);
    if (child == 0) {
        int client = socket(AF_INET, SOCK_STREAM, 0);
        _exit(connect(client, (struct sockaddr *)&address, sizeof address) == 0 ? 0 : 1);
    }
    finish(&call);
    CHECK(call.result >= 0 && fcntl(call.result, F_GETFD) == FD_CLOEXEC);
    CHECK(waitpid(child, &status, 0) == child && status == 0);
    close(call.result);
    close(server);
}

static void accept_timeout(void) {
    struct timeval limit = { 0, 90000 };
    struct sockaddr_in address;
    struct call call;
    int server = listener(&address);
    CHECK(setsockopt(server, SOL_SOCKET, SO_RCVTIMEO, &limit, sizeof limit) == 0);
    start(&call, server, call_accept);
    finish(&call);
    CHECK(call.result == -1 && call.error == EAGAIN && call.took >= 85);
    CHECK(fcntl(server, F_SETFL, O_NONBLOCK) == 0);
    CHECK(accept(server, NULL, NULL) == -1 && errno == EAGAIN);
    close(server);
}

static int copy_from;

static ssize_t call_sendfile(struct call *call) { return sendfile(call->fd, copy_from, NULL, 5); }
static ssize_t call_splice(struct call *call) { return splice(copy_from, NULL, call->fd, NULL, 5, 0); }

/* Returns how much it took to fill the pipe. */
static size_t fill(int fd) {
    static const char data[4096];
    size_t total = 0;
    ssize_t count;
    CHECK(fcntl(fd, F_SETFL, O_NONBLOCK) == 0);
    while ((count = write(fd, data, sizeof data)) > 0) total += count;
    CHECK(errno == EAGAIN && fcntl(fd, F_SETFL, 0) == 0);
    return total;
}

static void drain(int fd, size_t total) {
    static char data[4096];
    while (total > 0) {
        ssize_t count = read(fd, data, total < sizeof data ? total : sizeof data);
        CHECK(count > 0);
        total -= count;
    }
}

/* A terminal whose output nobody reads takes only so much. */
static size_t full_terminal(int *master, int *slave) {
    char name[64];
    *master = posix_openpt(O_RDWR | O_NOCTTY);
    CHECK(*master >= 0 && grantpt(*master) == 0 && unlockpt(*master) == 0);
    CHECK(ptsname_r(*master, name, sizeof name) == 0);
    CHECK((*slave = open(name, O_RDWR | O_NOCTTY)) >= 0);
    size_t total = fill(*slave);
    CHECK(total >= 4096 && total <= 1 << 20);
    return total;
}

static char large[200000];
static ssize_t call_write_large(struct call *c) { return write(c->fd, large, sizeof large); }

/* Its writer waits, and then the whole write is done. */
static void terminal_full(void) {
    int master, slave;
    char data[16];
    struct call call;
    size_t total = full_terminal(&master, &slave);
    memset(large, 'l', sizeof large);
    start(&call, slave, call_write_large);
    drain(master, total);
    finish(&call);
    CHECK(call.result == sizeof large);
    drain(master, sizeof large - 1);
    CHECK(read(master, data, sizeof data) == 1 && data[0] == 'l');
    /* Discarding what nobody read makes room, too. */
    total = fill(slave);
    start(&call, slave, call_write_large);
    CHECK(tcflush(slave, TCOFLUSH) == 0);
    finish(&call);
    CHECK(call.result == sizeof large);
    close(slave);
    close(master);
}

/* The end of the other side ends the wait. */
static void terminal_full_closed(void) {
    void (*broken)(int) = signal(SIGPIPE, SIG_IGN);
    int master, slave;
    struct call call;
    full_terminal(&master, &slave);
    start(&call, slave, call_write_large);
    close(master);
    finish(&call);
    CHECK(call.result == -1 && call.error == EIO);
    close(slave);
    signal(SIGPIPE, broken);
}

/* So does a signal, and nothing is written then. */
static void terminal_full_signal(void) {
    struct sigaction action = { .sa_handler = on_signal }, old;
    int master, slave;
    char data[16];
    struct call call;
    size_t total = full_terminal(&master, &slave);
    CHECK(sigaction(SIGUSR1, &action, &old) == 0);
    caught = 0;
    start(&call, slave, call_write_large);
    CHECK(pthread_kill(call.thread, SIGUSR1) == 0);
    finish(&call);
    CHECK(call.result == -1 && call.error == EINTR && caught == 1);
    CHECK(sigaction(SIGUSR1, &old, NULL) == 0);
    drain(master, total);
    CHECK(fcntl(master, F_SETFL, O_NONBLOCK) == 0);
    CHECK(read(master, data, sizeof data) == -1 && errno == EAGAIN);
    close(slave);
    close(master);
}

/* From a file to a pipe that has no room. */
static void copies_to_pipe(void) {
    char data[8];
    int ends[2];
    struct call call;
    CHECK(pipe(ends) == 0);
    copy_from = open("/tmp/blocked-calls", O_RDWR | O_CREAT | O_TRUNC, 0600);
    CHECK(copy_from >= 0 && write(copy_from, "bytes", 5) == 5 && lseek(copy_from, 0, SEEK_SET) == 0);
    size_t total = fill(ends[1]);
    start(&call, ends[1], call_sendfile);
    drain(ends[0], total);
    finish(&call);
    CHECK(call.result == 5 && read(ends[0], data, sizeof data) == 5 && memcmp(data, "bytes", 5) == 0);
    CHECK(lseek(copy_from, 0, SEEK_CUR) == 5);
    close(copy_from);
    close(ends[0]);
    close(ends[1]);
    unlink("/tmp/blocked-calls");
}

static void close_pipes(int first[2], int second[2]) {
    for (int i = 0; i < 2; i++) {
        close(first[i]);
        close(second[i]);
    }
}

static void copies_from_empty_pipe(void) {
    char data[8];
    int from[2], to[2];
    struct call call;
    CHECK(pipe(from) == 0 && pipe(to) == 0);
    CHECK(splice(from[0], NULL, to[1], NULL, 5, SPLICE_F_NONBLOCK) == -1 && errno == EAGAIN);
    copy_from = from[0];
    start(&call, to[1], call_splice);
    CHECK(write(from[1], "empty", 5) == 5);
    finish(&call);
    CHECK(call.result == 5 && read(to[0], data, sizeof data) == 5 && memcmp(data, "empty", 5) == 0);
    close_pipes(from, to);
}

static void copies_to_full_pipe(void) {
    char data[8];
    int from[2], to[2];
    struct call call;
    CHECK(pipe(from) == 0 && pipe(to) == 0);
    size_t total = fill(to[1]);
    CHECK(write(from[1], "fully", 5) == 5);
    copy_from = from[0];
    start(&call, to[1], call_splice);
    drain(to[0], total);
    finish(&call);
    CHECK(call.result == 5 && read(to[0], data, sizeof data) == 5 && memcmp(data, "fully", 5) == 0);
    close_pipes(from, to);
}

static struct timespec until;

static ssize_t call_mq_receive(struct call *call) {
    unsigned priority = 0;
    ssize_t count = mq_receive(call->fd, call->data, sizeof call->data, &priority);
    call->from_length = priority;
    return count;
}

static ssize_t call_mq_send(struct call *call) { return mq_send(call->fd, "second", 6, 3); }

static ssize_t call_mq_timedreceive(struct call *call) {
    return mq_timedreceive(call->fd, call->data, sizeof call->data, NULL, &until);
}

/* A queue with room for one message. */
static mqd_t queue(void) {
    struct mq_attr attributes = { .mq_maxmsg = 1, .mq_msgsize = 64 };
    mqd_t fd = mq_open("/blocked-calls", O_RDWR | O_CREAT | O_EXCL, 0600, &attributes);
    CHECK(fd != (mqd_t)-1 && mq_unlink("/blocked-calls") == 0);
    return fd;
}

static void message_received(void) {
    struct call call;
    mqd_t fd = queue();
    start(&call, fd, call_mq_receive);
    CHECK(mq_send(fd, "first", 5, 7) == 0);
    finish(&call);
    CHECK(call.result == 5 && memcmp(call.data, "first", 5) == 0 && call.from_length == 7);
    mq_close(fd);
}

static void message_sent(void) {
    char data[64];
    struct call call;
    mqd_t fd = queue();
    CHECK(mq_send(fd, "first", 5, 0) == 0);
    start(&call, fd, call_mq_send);
    CHECK(mq_receive(fd, data, sizeof data, NULL) == 5);
    finish(&call);
    CHECK(call.result == 0);
    CHECK(mq_receive(fd, data, sizeof data, NULL) == 6 && memcmp(data, "second", 6) == 0);

    struct mq_attr attributes = { .mq_flags = O_NONBLOCK };
    CHECK(mq_setattr(fd, &attributes, NULL) == 0);
    CHECK(mq_receive(fd, data, sizeof data, NULL) == -1 && errno == EAGAIN);
    mq_close(fd);
}

static void message_queue_timeout(void) {
    struct timespec now;
    struct call call;
    mqd_t fd = queue();
    clock_gettime(CLOCK_REALTIME, &until);
    until.tv_nsec += 90000000;
    if (until.tv_nsec >= 1000000000) {
        until.tv_nsec -= 1000000000;
        until.tv_sec++;
    }
    start(&call, fd, call_mq_timedreceive);
    finish(&call);
    clock_gettime(CLOCK_REALTIME, &now);
    CHECK(call.result == -1 && call.error == ETIMEDOUT);
    CHECK(now.tv_sec > until.tv_sec || (now.tv_sec == until.tv_sec && now.tv_nsec >= until.tv_nsec));
    mq_close(fd);
}

static volatile sig_atomic_t notified;
static void on_notice(int number) { (void)number; notified++; }
static ssize_t call_poll(struct call *call) {
    (void)call;
    return poll(NULL, 0, -1);
}

/* A message that a waiting receiver takes notifies nobody. The next one does,
 * and the signal ends the call in which its receiver waits. */
static void message_queue_notice(void) {
    char data[64];
    struct sigaction action = { .sa_handler = on_notice };
    struct sigevent event = { .sigev_notify = SIGEV_SIGNAL, .sigev_signo = SIGUSR2 };
    struct call call;
    sigset_t block;
    mqd_t fd = queue();
    notified = 0;
    CHECK(sigaction(SIGUSR2, &action, NULL) == 0 && mq_notify(fd, &event) == 0);
    start(&call, fd, call_mq_receive);
    CHECK(mq_send(fd, "taken", 5, 0) == 0);
    finish(&call);
    CHECK(call.result == 5 && notified == 0);

    start(&call, -1, call_poll);
    sigemptyset(&block);
    sigaddset(&block, SIGUSR2);
    CHECK(pthread_sigmask(SIG_BLOCK, &block, NULL) == 0);
    CHECK(mq_send(fd, "told", 4, 0) == 0);
    finish(&call);
    CHECK(call.result == -1 && call.error == EINTR && notified == 1);
    CHECK(pthread_sigmask(SIG_UNBLOCK, &block, NULL) == 0);
    CHECK(mq_receive(fd, data, sizeof data, NULL) == 4);
    mq_close(fd);
}

struct message { long type; char text[64]; };

static ssize_t call_msgrcv(struct call *call) {
    struct message message;
    ssize_t count = msgrcv(call->fd, &message, sizeof message.text, 2, 0);
    if (count > 0) memcpy(call->data, message.text, count);
    return count;
}

static ssize_t call_msgsnd(struct call *call) {
    struct message message = { 3, "waited" };
    return msgsnd(call->fd, &message, 6, 0);
}

static void send_message(int id, long type, const char *text) {
    struct message message = { type, "" };
    strcpy(message.text, text);
    CHECK(msgsnd(id, &message, strlen(text), IPC_NOWAIT) == 0);
}

static void set_room(int id, unsigned long bytes) {
    struct msqid_ds state;
    CHECK(msgctl(id, IPC_STAT, &state) == 0);
    state.msg_qbytes = bytes;
    CHECK(msgctl(id, IPC_SET, &state) == 0);
}

static void sysv_received(void) {
    struct call call;
    int id = msgget(IPC_PRIVATE, 0600);
    CHECK(id >= 0);
    start(&call, id, call_msgrcv);
    /* Not the type it waits for. */
    send_message(id, 1, "other");
    usleep(20000);
    send_message(id, 2, "wanted");
    finish(&call);
    CHECK(call.result == 6 && memcmp(call.data, "wanted", 6) == 0);
    CHECK(msgctl(id, IPC_RMID, NULL) == 0);
}

/* A receiver makes room for a sender. */
static void sysv_sent(void) {
    struct message message;
    struct call call;
    int id = msgget(IPC_PRIVATE, 0600);
    CHECK(id >= 0);
    set_room(id, 8);
    send_message(id, 1, "other");
    start(&call, id, call_msgsnd);
    CHECK(msgrcv(id, &message, sizeof message.text, 0, IPC_NOWAIT) == 5);
    finish(&call);
    CHECK(call.result == 0 && msgrcv(id, &message, sizeof message.text, 3, IPC_NOWAIT) == 6);
    CHECK(memcmp(message.text, "waited", 6) == 0 && msgctl(id, IPC_RMID, NULL) == 0);
}

/* So does an owner who lets the queue hold more. */
static void sysv_grown(void) {
    struct call call;
    int id = msgget(IPC_PRIVATE, 0600);
    CHECK(id >= 0);
    set_room(id, 4);
    start(&call, id, call_msgsnd);
    set_room(id, 64);
    finish(&call);
    CHECK(call.result == 0 && msgctl(id, IPC_RMID, NULL) == 0);
}

static void sysv_removed(void) {
    struct call call;
    int id = msgget(IPC_PRIVATE, 0600);
    CHECK(id >= 0);
    start(&call, id, call_msgrcv);
    CHECK(msgctl(id, IPC_RMID, NULL) == 0);
    finish(&call);
    CHECK(call.result == -1 && call.error == EIDRM);
}

union semun { int val; struct semid_ds *buf; unsigned short *array; };

static struct sembuf operations[2];
static int operation_count;

static ssize_t call_semop(struct call *call) { return semop(call->fd, operations, operation_count); }

static void operate(int count, struct sembuf first, struct sembuf second) {
    operations[0] = first;
    operations[1] = second;
    operation_count = count;
}

static const struct sembuf none, give = { 0, 1, 0 };

static int semaphore_set(int first) {
    union semun value = { .val = first };
    int id = semget(IPC_PRIVATE, 2, 0600);
    CHECK(id >= 0 && semctl(id, 0, SETVAL, value) == 0);
    return id;
}

static void semaphore_taken(void) {
    struct sembuf one = give;
    struct call call;
    int id = semaphore_set(0);
    operate(1, (struct sembuf){ 0, -1, 0 }, none);
    start(&call, id, call_semop);
    CHECK(semctl(id, 0, GETNCNT) == 1 && semctl(id, 0, GETZCNT) == 0 && semctl(id, 1, GETNCNT) == 0);
    CHECK(semop(id, &one, 1) == 0);
    finish(&call);
    CHECK(call.result == 0 && semctl(id, 0, GETVAL) == 0 && semctl(id, 0, GETNCNT) == 0);
    CHECK(semctl(id, 0, IPC_RMID) == 0);
}

static void semaphore_zero(void) {
    union semun value = { .val = 0 };
    struct call call;
    int id = semaphore_set(2);
    operate(1, (struct sembuf){ 0, 0, 0 }, none);
    start(&call, id, call_semop);
    CHECK(semctl(id, 0, GETZCNT) == 1 && semctl(id, 0, GETNCNT) == 0);
    CHECK(semctl(id, 0, SETVAL, value) == 0);
    finish(&call);
    CHECK(call.result == 0 && semctl(id, 0, IPC_RMID) == 0);
}

static void semaphores_set(void) {
    unsigned short values[2] = { 0, 1 };
    union semun value = { .array = values };
    struct call call;
    int id = semaphore_set(1);
    operate(2, (struct sembuf){ 0, 0, 0 }, (struct sembuf){ 1, -1, 0 });
    start(&call, id, call_semop);
    CHECK(semctl(id, 0, SETALL, value) == 0);
    finish(&call);
    CHECK(call.result == 0 && semctl(id, 1, GETVAL) == 0 && semctl(id, 0, IPC_RMID) == 0);
}

/* The first operation waits. When it can be done, the second cannot, and does
 * not want to wait. */
static void semaphore_refused(void) {
    struct sembuf one = give;
    struct call call;
    int id = semaphore_set(0);
    operate(2, (struct sembuf){ 0, -1, 0 }, (struct sembuf){ 1, -1, IPC_NOWAIT });
    start(&call, id, call_semop);
    CHECK(semop(id, &one, 1) == 0);
    finish(&call);
    CHECK(call.result == -1 && call.error == EAGAIN && semctl(id, 0, GETVAL) == 1);
    CHECK(semctl(id, 0, IPC_RMID) == 0);
}

static void semaphores_removed(void) {
    struct call call;
    int id = semaphore_set(0);
    operate(1, (struct sembuf){ 0, -1, 0 }, none);
    start(&call, id, call_semop);
    CHECK(semctl(id, 0, IPC_RMID) == 0);
    finish(&call);
    CHECK(call.result == -1 && call.error == EIDRM);
}

static struct pollfd watched[2];
static int watched_count;

static ssize_t call_poll_fds(struct call *call) { return poll(watched, watched_count, call->fd); }

static ssize_t call_select(struct call *call) {
    struct timeval limit = { 0, call->fd * 1000 };
    fd_set reads, writes;
    FD_ZERO(&reads);
    FD_ZERO(&writes);
    FD_SET(watched[0].fd, watched[0].events == POLLIN ? &reads : &writes);
    ssize_t count = select(watched[0].fd + 1, &reads, &writes, NULL, call->fd < 0 ? NULL : &limit);
    call->from_length = FD_ISSET(watched[0].fd, &reads) + 2 * FD_ISSET(watched[0].fd, &writes);
    return count;
}

static void watch(struct call *call, int fd, short events) {
    static int quiet[2] = { -1, -1 };
    if (quiet[0] < 0) CHECK(pipe(quiet) == 0);
    /* It is not alone, and not the first. */
    watched[0] = (struct pollfd){ quiet[0], POLLIN, 0 };
    watched[1] = (struct pollfd){ fd, events, 0 };
    watched_count = 2;
    start(call, -1, call_poll_fds);
}

static void saw(struct call *call, short events) {
    finish(call);
    CHECK(call->result == 1 && watched[0].revents == 0 && watched[1].revents == events);
}

static void poll_pipe(void) {
    int ends[2];
    struct call call;
    CHECK(pipe(ends) == 0);
    watch(&call, ends[0], POLLIN);
    CHECK(write(ends[1], "x", 1) == 1);
    saw(&call, POLLIN);
    close(ends[0]);
    close(ends[1]);
}

static void poll_hangup(void) {
    int ends[2];
    struct call call;
    CHECK(pipe(ends) == 0);
    watch(&call, ends[0], POLLIN);
    close(ends[1]);
    saw(&call, POLLHUP);
    close(ends[0]);
}

static void poll_room(void) {
    int ends[2];
    struct call call;
    CHECK(pipe(ends) == 0);
    size_t total = fill(ends[1]);
    watch(&call, ends[1], POLLOUT);
    drain(ends[0], total);
    saw(&call, POLLOUT);
    close(ends[0]);
    close(ends[1]);
}

static void poll_listener(void) {
    struct sockaddr_in address;
    struct call call;
    int server = listener(&address), client = socket(AF_INET, SOCK_STREAM, 0);
    watch(&call, server, POLLIN);
    CHECK(connect(client, (struct sockaddr *)&address, sizeof address) == 0);
    saw(&call, POLLIN);
    close(client);
    close(server);
}

static void poll_datagram(void) {
    struct sockaddr_in here, there;
    struct call call;
    int receiver = udp_socket(&here), sender = udp_socket(&there);
    watch(&call, receiver, POLLIN);
    CHECK(sendto(sender, "x", 1, 0, (struct sockaddr *)&here, sizeof here) == 1);
    saw(&call, POLLIN);
    close(receiver);
    close(sender);
}

static void poll_event(void) {
    struct call call;
    int fd = eventfd(0, 0);
    watch(&call, fd, POLLIN);
    CHECK(eventfd_write(fd, 1) == 0);
    saw(&call, POLLIN);
    close(fd);
}

static void poll_timer(void) {
    struct itimerspec at = { .it_value = { 0, 90000000 } };
    struct call call;
    int fd = timerfd_create(CLOCK_MONOTONIC, 0);
    CHECK(fd >= 0 && timerfd_settime(fd, 0, &at, NULL) == 0);
    watch(&call, fd, POLLIN);
    saw(&call, POLLIN);
    close(fd);
}

static void poll_terminal(void) {
    struct call call;
    int master = posix_openpt(O_RDWR | O_NOCTTY);
    CHECK(master >= 0 && grantpt(master) == 0 && unlockpt(master) == 0);
    int slave = open(ptsname(master), O_RDWR | O_NOCTTY);
    CHECK(slave >= 0);
    watch(&call, slave, POLLIN);
    CHECK(write(master, "x\n", 2) == 2);
    saw(&call, POLLIN);
    close(slave);
    close(master);
}

static void poll_terminal_room(void) {
    int master, slave;
    struct call call;
    size_t total = full_terminal(&master, &slave);
    watch(&call, slave, POLLOUT);
    drain(master, total);
    saw(&call, POLLOUT);
    close(slave);
    close(master);
}

/* An epoll that watches another. */
static void poll_epoll(void) {
    struct epoll_event event = { .events = EPOLLIN };
    struct call call;
    int ends[2], inner = epoll_create1(0), outer = epoll_create1(0);
    CHECK(inner >= 0 && outer >= 0 && pipe(ends) == 0);
    CHECK(epoll_ctl(inner, EPOLL_CTL_ADD, ends[0], &event) == 0);
    CHECK(epoll_ctl(outer, EPOLL_CTL_ADD, inner, &event) == 0);
    watch(&call, outer, POLLIN);
    CHECK(write(ends[1], "x", 1) == 1);
    saw(&call, POLLIN);
    close(outer);
    close(inner);
    close(ends[0]);
    close(ends[1]);
}

/* What it watches is added to the epoll while the poll waits. */
static void poll_epoll_added(void) {
    struct epoll_event event = { .events = EPOLLIN };
    struct call call;
    int ready = eventfd(1, 0), epoll = epoll_create1(0);
    watch(&call, epoll, POLLIN);
    CHECK(epoll_ctl(epoll, EPOLL_CTL_ADD, ready, &event) == 0);
    saw(&call, POLLIN);
    close(epoll);
    close(ready);

    /* It may have to wait on, for what was added. */
    struct itimerspec at = { .it_value = { 0, 50000000 } };
    int timer = timerfd_create(CLOCK_MONOTONIC, 0);
    CHECK((epoll = epoll_create1(0)) >= 0);
    watch(&call, epoll, POLLIN);
    CHECK(epoll_ctl(epoll, EPOLL_CTL_ADD, timer, &event) == 0);
    usleep(20000);
    CHECK(timerfd_settime(timer, 0, &at, NULL) == 0);
    saw(&call, POLLIN);
    close(epoll);
    close(timer);
}

static void poll_shutdown(void) {
    int pair[2];
    struct call call;
    CHECK(socketpair(AF_UNIX, SOCK_STREAM, 0, pair) == 0);
    watch(&call, pair[0], POLLRDHUP);
    CHECK(shutdown(pair[1], SHUT_WR) == 0);
    saw(&call, POLLRDHUP);
    close(pair[0]);
    close(pair[1]);
}

static void poll_time(void) {
    int ends[2];
    struct call call;
    CHECK(pipe(ends) == 0);
    watched[0] = (struct pollfd){ ends[0], POLLIN, 99 };
    watched_count = 1;
    start(&call, 90, call_poll_fds);
    finish(&call);
    CHECK(call.result == 0 && call.took >= 85 && watched[0].revents == 0);
    close(ends[0]);
    close(ends[1]);
}

static ssize_t call_ppoll(struct call *call) {
    struct timespec limit = { 5, 0 };
    sigset_t open, before, after;
    sigemptyset(&open);
    sigemptyset(&before);
    sigaddset(&before, SIGUSR2);
    if (pthread_sigmask(SIG_BLOCK, &before, NULL)) return -2;
    ssize_t count = ppoll(watched, watched_count, &limit, &open);
    int error = errno;
    pthread_sigmask(SIG_BLOCK, NULL, &after);
    call->from_length = sigismember(&after, SIGUSR2);
    errno = error;
    return count;
}

static ssize_t call_pselect(struct call *call) {
    struct timespec limit = { 5, 0 };
    sigset_t open, before, after;
    fd_set reads;
    FD_ZERO(&reads);
    FD_SET(watched[0].fd, &reads);
    sigemptyset(&open);
    sigemptyset(&before);
    sigaddset(&before, SIGUSR2);
    if (pthread_sigmask(SIG_BLOCK, &before, NULL)) return -2;
    ssize_t count = pselect(watched[0].fd + 1, &reads, NULL, NULL, &limit, &open);
    int error = errno;
    pthread_sigmask(SIG_BLOCK, NULL, &after);
    call->from_length = sigismember(&after, SIGUSR2);
    errno = error;
    return count;
}

/* The mask counts only while the call waits, whichever way it ends. */
static void masked(ssize_t (*make)(struct call *), int by_signal) {
    struct sigaction action = { .sa_handler = on_notice };
    int ends[2];
    struct call call;
    notified = 0;
    CHECK(pipe(ends) == 0 && sigaction(SIGUSR2, &action, NULL) == 0);
    watched[0] = (struct pollfd){ ends[0], POLLIN, 0 };
    watched_count = 1;
    start(&call, -1, make);
    if (by_signal) CHECK(pthread_kill(call.thread, SIGUSR2) == 0);
    else CHECK(write(ends[1], "x", 1) == 1);
    finish(&call);
    if (by_signal) CHECK(call.result == -1 && call.error == EINTR && notified == 1);
    else CHECK(call.result == 1 && notified == 0);
    CHECK(call.from_length == 1);
    close(ends[0]);
    close(ends[1]);
}
static void ppoll_signal(void) { masked(call_ppoll, 1); }
static void ppoll_ready(void) { masked(call_ppoll, 0); }
static void pselect_signal(void) { masked(call_pselect, 1); }
static void pselect_ready(void) { masked(call_pselect, 0); }

static void select_ready(void) {
    int ends[2];
    struct call call;
    CHECK(pipe(ends) == 0);
    watched[0] = (struct pollfd){ ends[0], POLLIN, 0 };
    start(&call, -1, call_select);
    CHECK(write(ends[1], "x", 1) == 1);
    finish(&call);
    CHECK(call.result == 1 && call.from_length == 1);
    close(ends[0]);
    close(ends[1]);
}

static void select_time(void) {
    int ends[2];
    struct call call;
    CHECK(pipe(ends) == 0);
    watched[0] = (struct pollfd){ ends[0], POLLIN, 0 };
    start(&call, 90, call_select);
    finish(&call);
    CHECK(call.result == 0 && call.took >= 85 && call.from_length == 0);
    struct timespec wrong = { 0, 1000000000 };
    CHECK(pselect(0, NULL, NULL, NULL, &wrong, NULL) == -1 && errno == EINVAL);
    close(ends[0]);
    close(ends[1]);
}

static void poll_cancel(void) {
    struct call call;
    void *result;
    watch(&call, -1, 0);
    CHECK(pthread_cancel(call.thread) == 0);
    CHECK(pthread_join(call.thread, &result) == 0 && result == PTHREAD_CANCELED);
}

/* An open of a FIFO waits for the other side. */
static ssize_t call_open(struct call *c) { return open("/tmp/blocked-fifo", c->fd); }

static void open_waits(int mine, int other) {
    struct call call;
    unlink("/tmp/blocked-fifo");
    CHECK(mkfifo("/tmp/blocked-fifo", 0600) == 0);
    start(&call, mine, call_open);
    /* What waits is the open, not the name. */
    int last = open("/tmp/blocked-fifo", other);
    CHECK(last >= 0 && unlink("/tmp/blocked-fifo") == 0);
    finish(&call);
    CHECK(call.result >= 0 && call.result != last);
    int out = mine == O_WRONLY ? (int)call.result : last, in = mine == O_WRONLY ? last : (int)call.result;
    char byte;
    CHECK(write(out, "x", 1) == 1 && read(in, &byte, 1) == 1 && byte == 'x');
    close(out);
    close(in);
}

static void open_reads(void) { open_waits(O_RDONLY, O_WRONLY); }
static void open_writes(void) { open_waits(O_WRONLY, O_RDONLY); }

static void open_cancelled(void) {
    struct call call;
    void *result;
    unlink("/tmp/blocked-fifo");
    CHECK(mkfifo("/tmp/blocked-fifo", 0600) == 0);
    start(&call, O_RDONLY, call_open);
    CHECK(pthread_cancel(call.thread) == 0);
    CHECK(pthread_join(call.thread, &result) == 0 && result == PTHREAD_CANCELED);
    /* It gave up its place: no reader is there. */
    CHECK(open("/tmp/blocked-fifo", O_WRONLY | O_NONBLOCK) == -1 && errno == ENXIO);
    CHECK(unlink("/tmp/blocked-fifo") == 0);
}

/* Timers that send this program a signal. */
static void hold_signal(int signal) {
    sigset_t held;
    sigemptyset(&held);
    sigaddset(&held, signal);
    CHECK(pthread_sigmask(SIG_BLOCK, &held, NULL) == 0);
}

/* Wait for a held signal; zero if it does not come in time. */
static int expect_signal(int signal, int milliseconds, siginfo_t *info) {
    struct timespec limit = { milliseconds / 1000, milliseconds % 1000 * 1000000L };
    sigset_t wanted;
    sigemptyset(&wanted);
    sigaddset(&wanted, signal);
    int got = sigtimedwait(&wanted, info, &limit);
    CHECK(got == signal || (got == -1 && errno == EAGAIN));
    return got == signal;
}

static void timer_repeats(void) {
    hold_signal(SIGALRM);
    struct itimerval every = { { 0, 30000 }, { 0, 5000 } }, left, none = { 0 };
    long long start = now_ms();
    CHECK(setitimer(ITIMER_REAL, &every, NULL) == 0);
    for (int i = 0; i < 5; i++) CHECK(expect_signal(SIGALRM, 5000, NULL));
    CHECK(now_ms() - start >= 124);
    CHECK(getitimer(ITIMER_REAL, &left) == 0 && left.it_interval.tv_usec == 30000);
    CHECK(left.it_value.tv_sec == 0 && left.it_value.tv_usec > 0 && left.it_value.tv_usec <= 30000);
    CHECK(setitimer(ITIMER_REAL, &none, &left) == 0 && left.it_interval.tv_usec == 30000);
    while (expect_signal(SIGALRM, 0, NULL)) {}
    CHECK(!expect_signal(SIGALRM, 80, NULL));
    every.it_value.tv_usec = 1000000;
    CHECK(setitimer(ITIMER_REAL, &every, NULL) == -1 && errno == EINVAL);
}

static void timer_alarm(void) {
    hold_signal(SIGALRM);
    CHECK(alarm(100) == 0 && alarm(1) == 100);
    long long start = now_ms();
    CHECK(expect_signal(SIGALRM, 10000, NULL) && now_ms() - start >= 990);
    CHECK(alarm(0) == 0);
}

static timer_t new_timer(clockid_t clock, int notify, int value) {
    struct sigevent event = { .sigev_notify = notify, .sigev_signo = SIGUSR2, .sigev_value.sival_int = value };
    timer_t timer;
    CHECK(timer_create(clock, &event, &timer) == 0);
    return timer;
}

static void timer_overrun(void) {
    hold_signal(SIGUSR2);
    timer_t timer = new_timer(CLOCK_MONOTONIC, SIGEV_SIGNAL, 42);
    struct itimerspec every = { { 0, 10000000 }, { 0, 10000000 } }, left, none = { 0 };
    CHECK(timer_settime(timer, 0, &every, NULL) == 0);
    /* Busy, not waiting: it runs out all the same. */
    for (long long start = now_ms(); now_ms() - start < 105;) {}
    CHECK(timer_gettime(timer, &left) == 0);
    CHECK(left.it_interval.tv_nsec == 10000000 && left.it_value.tv_nsec > 0 && left.it_value.tv_nsec <= 10000000);
    siginfo_t info;
    CHECK(expect_signal(SIGUSR2, 5000, &info));
    CHECK(info.si_code == SI_TIMER && info.si_value.sival_int == 42);
    CHECK(info.si_overrun >= 8 && timer_getoverrun(timer) == info.si_overrun);
    CHECK(timer_settime(timer, 0, &none, &left) == 0 && left.it_interval.tv_nsec == 10000000);
    CHECK(timer_gettime(timer, &left) == 0 && left.it_value.tv_nsec == 0 && left.it_interval.tv_nsec == 0);
    CHECK(timer_delete(timer) == 0 && timer_gettime(timer, &left) == -1 && errno == EINVAL);
}

static void timer_absolute(void) {
    hold_signal(SIGUSR2);
    clockid_t clocks[] = { CLOCK_REALTIME, CLOCK_MONOTONIC };
    for (int i = 0; i < 2; i++) {
        timer_t timer = new_timer(clocks[i], SIGEV_SIGNAL, i);
        struct itimerspec at = { 0 }, left;
        struct timespec now;
        clock_gettime(clocks[i], &at.it_value);
        at.it_value.tv_nsec += 60000000;
        if (at.it_value.tv_nsec >= 1000000000) at.it_value.tv_nsec -= 1000000000, at.it_value.tv_sec++;
        CHECK(timer_settime(timer, TIMER_ABSTIME, &at, NULL) == 0);
        /* Each Worker of a browser has a clock of its own, some of which count
         * in milliseconds. */
        CHECK(timer_gettime(timer, &left) == 0 && left.it_value.tv_sec == 0 && left.it_value.tv_nsec <= 62000000);
        CHECK(expect_signal(SIGUSR2, 5000, NULL));
        clock_gettime(clocks[i], &now);
        CHECK(now.tv_sec > at.it_value.tv_sec
            || (now.tv_sec == at.it_value.tv_sec && now.tv_nsec >= at.it_value.tv_nsec));
        /* A time that has passed is due at once. */
        CHECK(timer_settime(timer, TIMER_ABSTIME, &at, NULL) == 0 && expect_signal(SIGUSR2, 5000, NULL));
        CHECK(timer_delete(timer) == 0);
    }
}

static void timer_silent(void) {
    timer_t timer = new_timer(CLOCK_MONOTONIC, SIGEV_NONE, 0);
    struct itimerspec once = { .it_value = { 0, 30000000 } }, left;
    CHECK(timer_settime(timer, 0, &once, NULL) == 0);
    CHECK(timer_gettime(timer, &left) == 0 && left.it_value.tv_nsec > 0);
    usleep(40000);
    CHECK(timer_gettime(timer, &left) == 0 && left.it_value.tv_nsec == 0);
    CHECK(timer_delete(timer) == 0);
}

static void timer_ends(void) {
    pid_t child = fork();
    if (child == 0) {
        sigset_t none;
        sigemptyset(&none);
        sigprocmask(SIG_SETMASK, &none, NULL);
        struct itimerval once = { .it_value = { 0, 20000 } };
        setitimer(ITIMER_REAL, &once, NULL);
        for (;;) pause();
    }
    int status;
    CHECK(child > 0 && waitpid(child, &status, 0) == child);
    CHECK(WIFSIGNALED(status) && WTERMSIG(status) == SIGALRM);
}

static volatile sig_atomic_t rang;
static void ring(int signal) { (void)signal; rang++; }

static void timer_interrupts(void) {
    struct sigaction action = { .sa_handler = ring }, before;
    struct itimerval every = { { 0, 20000 }, { 0, 20000 } }, none = { 0 };
    sigset_t alarms;
    sigemptyset(&alarms);
    sigaddset(&alarms, SIGALRM);
    int ends[2];
    char byte;
    CHECK(pipe(ends) == 0 && sigaction(SIGALRM, &action, &before) == 0);
    CHECK(pthread_sigmask(SIG_UNBLOCK, &alarms, NULL) == 0 && setitimer(ITIMER_REAL, &every, NULL) == 0);
    for (int i = 0; i < 3; i++) CHECK(read(ends[0], &byte, 1) == -1 && errno == EINTR);
    CHECK(rang >= 3 && setitimer(ITIMER_REAL, &none, NULL) == 0);
    CHECK(sigaction(SIGALRM, &before, NULL) == 0);
    close(ends[0]);
    close(ends[1]);
}

/* Half a second of sound is played before either of these ends. */
static void sound_ends(void) {
    static char silence[4000];
    int fd = open("/dev/dsp", O_WRONLY), format = AFMT_U8, channels = 1, rate = 8000;
    memset(silence, 0x80, sizeof silence);
    CHECK(fd >= 0 && ioctl(fd, SNDCTL_DSP_SETFMT, &format) == 0 && ioctl(fd, SNDCTL_DSP_CHANNELS, &channels) == 0);
    CHECK(ioctl(fd, SNDCTL_DSP_SPEED, &rate) == 0 && rate == 8000);
    long long began = now_ms();
    CHECK(write(fd, silence, sizeof silence) == sizeof silence && ioctl(fd, SNDCTL_DSP_SYNC, 0) == 0);
    CHECK(now_ms() - began >= 400);
    began = now_ms();
    CHECK(write(fd, silence, sizeof silence) == sizeof silence && close(fd) == 0);
    CHECK(now_ms() - began >= 400);
}

enum { MEBIBYTE = 1 << 20 };

/* Longer than the kernel works for one caller at a time. */
static void random_bytes(void) {
    size_t length = 3 * MEBIBYTE + 29;
    unsigned char *bytes = calloc(length + 1, 1), any = 0;
    int fd = open("/dev/urandom", O_RDONLY);
    struct iovec parts[2] = { { bytes, MEBIBYTE + 5 }, { bytes + MEBIBYTE + 5, length - MEBIBYTE - 5 } };
    CHECK(bytes != NULL && fd >= 0);
    for (int how = 0; how < 3; how++) {
        memset(bytes, 0, length);
        ssize_t count = how == 0 ? getrandom(bytes, length, 0) : how == 1 ? read(fd, bytes, length) : readv(fd, parts, 2);
        CHECK(count == (ssize_t)length);
        for (size_t i = length - 29; i < length; i++) any |= bytes[i];
        CHECK(any != 0 && bytes[length] == 0);
    }
    close(fd);
    free(bytes);
}

/* A caught signal ends it with what there is. */
static void random_interrupted(void) {
    size_t length = 32 * MEBIBYTE;
    char *bytes = malloc(length);
    struct sigaction action = { .sa_handler = ring }, before;
    struct itimerval every = { { 0, 2000 }, { 0, 2000 } }, none = { 0 };
    sigset_t alarms;
    sigemptyset(&alarms);
    sigaddset(&alarms, SIGALRM);
    CHECK(bytes != NULL && sigaction(SIGALRM, &action, &before) == 0);
    CHECK(pthread_sigmask(SIG_UNBLOCK, &alarms, NULL) == 0 && setitimer(ITIMER_REAL, &every, NULL) == 0);
    ssize_t count;
    do count = getrandom(bytes, length, 0); while (count == -1 && errno == EINTR);
    CHECK(setitimer(ITIMER_REAL, &none, NULL) == 0);
    CHECK(count > 0 && count < (ssize_t)length && count % MEBIBYTE == 0);
    CHECK(sigaction(SIGALRM, &before, NULL) == 0);
    free(bytes);
}

/* Every kind of descriptor alone in an epoll, and nothing else going on. `open`
 * returns the descriptor to watch and may leave another one in `other`.
 * `change` makes it ready; without it, that happens by itself. */
struct kind { const char *name; int network; unsigned events; int (*open)(int *other); void (*change)(int fd, int other); };

static int open_timer(int *other) {
    struct itimerspec at = { .it_value = { 0, 90000000 } };
    int fd = timerfd_create(CLOCK_MONOTONIC, 0);
    (void)other;
    CHECK(fd >= 0 && timerfd_settime(fd, 0, &at, NULL) == 0);
    return fd;
}
static int open_idle_timer(int *other) { (void)other; return timerfd_create(CLOCK_MONOTONIC, 0); }
static void set_timer(int fd, int other) {
    struct itimerspec at = { .it_value = { 0, 20000000 } };
    (void)other;
    CHECK(timerfd_settime(fd, 0, &at, NULL) == 0);
}
static int open_signals(int *other) {
    sigset_t set;
    (void)other;
    sigemptyset(&set);
    sigaddset(&set, SIGUSR2);
    /* Threads started from now on have it blocked, too. */
    CHECK(pthread_sigmask(SIG_BLOCK, &set, NULL) == 0);
    return signalfd(-1, &set, 0);
}
static void send_signal(int fd, int other) {
    (void)fd, (void)other;
    CHECK(kill(getpid(), SIGUSR2) == 0);
}
static int open_event(int *other) { (void)other; return eventfd(0, 0); }
static void raise_event(int fd, int other) { (void)other; CHECK(eventfd_write(fd, 1) == 0); }
static int open_pipe(int *other) {
    int ends[2];
    CHECK(pipe(ends) == 0);
    *other = ends[1];
    return ends[0];
}
static void write_other(int fd, int other) { (void)fd; CHECK(write(other, "x\n", 2) == 2); }
static void close_other(int fd, int other) { (void)fd; CHECK(close(other) == 0); }
static int open_slave(int *other) {
    char name[64];
    int master = posix_openpt(O_RDWR | O_NOCTTY);
    CHECK(master >= 0 && grantpt(master) == 0 && unlockpt(master) == 0);
    CHECK(ptsname_r(master, name, sizeof name) == 0);
    *other = master;
    return open(name, O_RDWR | O_NOCTTY);
}
static int open_master(int *other) { int master, slave = open_slave(&master); *other = slave; return master; }
static int open_full_terminal(int *other) { int slave; full_terminal(other, &slave); return slave; }
static void read_terminal(int fd, int other) {
    static char data[4096];
    (void)fd;
    CHECK(fcntl(other, F_SETFL, O_NONBLOCK) == 0);
    while (read(other, data, sizeof data) > 0) {}
    CHECK(errno == EAGAIN);
}
static int open_udp(int *other) {
    struct sockaddr_in here, there;
    int fd = udp_socket(&here);
    *other = udp_socket(&there);
    CHECK(connect(*other, (struct sockaddr *)&here, sizeof here) == 0);
    return fd;
}
static int open_pair(int type, int *other) {
    int pair[2];
    CHECK(socketpair(AF_UNIX, type, 0, pair) == 0);
    *other = pair[1];
    return pair[0];
}
static int open_datagrams(int *other) { return open_pair(SOCK_DGRAM, other); }
static int open_stream(int *other) { return open_pair(SOCK_STREAM, other); }
static int open_full_datagrams(int *other) {
    static char data[1024];
    int fd = open_pair(SOCK_DGRAM, other);
    while (send(fd, data, sizeof data, MSG_DONTWAIT) > 0) {}
    CHECK(errno == EAGAIN);
    return fd;
}
static void take_datagrams(int fd, int other) {
    static char data[1024];
    (void)fd;
    while (recv(other, data, sizeof data, MSG_DONTWAIT) > 0) {}
}
static struct sockaddr_in listens_at;
static int open_listener(int *other) { (void)other; return listener(&listens_at); }
static void connect_to(int fd, int other) {
    int client = socket(AF_INET, SOCK_STREAM, 0);
    (void)fd, (void)other;
    CHECK(connect(client, (struct sockaddr *)&listens_at, sizeof listens_at) == 0);
    close(client);
}
static int open_connection(int *other) {
    int server = listener(&listens_at), client = socket(AF_INET, SOCK_STREAM, 0);
    CHECK(connect(client, (struct sockaddr *)&listens_at, sizeof listens_at) == 0);
    CHECK((*other = accept(server, NULL, NULL)) >= 0);
    close(server);
    return client;
}
static int open_sound(int *other) {
    static char silence[4096];
    int fd = open("/dev/dsp", O_WRONLY);
    (void)other;
    CHECK(fd >= 0 && ioctl(fd, SNDCTL_DSP_NONBLOCK, 0) == 0);
    while (write(fd, silence, sizeof silence) > 0) {}
    CHECK(errno == EAGAIN);
    return fd;
}

#define KIND(name, ...) { name, __VA_ARGS__ }
static const struct kind kinds[] = {
    KIND("timer", 0, EPOLLIN, open_timer, NULL),
    KIND("timer set late", 0, EPOLLIN, open_idle_timer, set_timer),
    KIND("signals", 0, EPOLLIN, open_signals, send_signal),
    KIND("event", 0, EPOLLIN, open_event, raise_event),
    KIND("pipe", 0, EPOLLIN, open_pipe, write_other),
    KIND("terminal", 0, EPOLLIN, open_slave, write_other),
    KIND("terminal master", 0, EPOLLIN, open_master, write_other),
    KIND("terminal hangup", 0, EPOLLHUP, open_slave, close_other),
    KIND("room on a terminal", 0, EPOLLOUT, open_full_terminal, read_terminal),
    KIND("datagrams", 0, EPOLLIN, open_datagrams, write_other),
    KIND("room for datagrams", 0, EPOLLOUT, open_full_datagrams, take_datagrams),
    KIND("stream", 0, EPOLLIN, open_stream, write_other),
    KIND("stream hangup", 0, EPOLLHUP, open_stream, close_other),
    KIND("sound", 0, EPOLLOUT, open_sound, NULL),
    KIND("UDP", 1, EPOLLIN, open_udp, write_other),
    KIND("listener", 1, EPOLLIN, open_listener, connect_to),
    KIND("connection", 1, EPOLLIN, open_connection, write_other),
};

static ssize_t call_epoll(struct call *call) {
    struct epoll_event event = { 0 };
    ssize_t count = epoll_wait(call->fd, &event, 1, -1);
    call->from_length = event.events;
    return count;
}

static void add(int epoll, int fd, unsigned events) {
    struct epoll_event event = { .events = events };
    CHECK(epoll_ctl(epoll, EPOLL_CTL_ADD, fd, &event) == 0);
}

/* `how`: by epoll_wait or by poll of the epoll. `where`: the descriptor is in
 * the epoll, in an epoll inside it, or added while the call waits. */
static void epoll_kinds(int network, int how, int where) {
    static char what[80];
    const char *name = current;
    for (size_t i = 0; i < sizeof kinds / sizeof *kinds; i++) {
        const struct kind *kind = &kinds[i];
        if (kind->network != network) continue;
        struct epoll_event event;
        struct call call;
        sigset_t before;
        int other = -1, inner = -1, epoll = epoll_create1(0);
        snprintf(what, sizeof what, "%s: %s", name, kind->name);
        current = what;
        CHECK(pthread_sigmask(SIG_SETMASK, NULL, &before) == 0);
        int fd = kind->open(&other);
        CHECK(epoll >= 0 && fd >= 0);
        if (where == 1) {
            CHECK((inner = epoll_create1(0)) >= 0);
            add(inner, fd, kind->events);
            add(epoll, inner, EPOLLIN);
        } else if (where == 0) {
            add(epoll, fd, kind->events);
        }
        if (how) watch(&call, epoll, POLLIN);
        else start(&call, epoll, call_epoll);
        if (where == 2) {
            add(epoll, fd, kind->events);
            /* The call looks at it, and has to wait on. */
            usleep(10000);
        }
        if (kind->change) kind->change(fd, other);
        if (how) {
            saw(&call, POLLIN);
        } else {
            finish(&call);
            CHECK(call.result == 1 && call.from_length & (inner < 0 ? kind->events : EPOLLIN));
        }
        CHECK(epoll_wait(inner < 0 ? epoll : inner, &event, 1, 0) == 1 && event.events & kind->events);
        if (kind->open == open_signals) {
            struct signalfd_siginfo info;
            CHECK(read(fd, &info, sizeof info) == sizeof info);
        }
        CHECK(pthread_sigmask(SIG_SETMASK, &before, NULL) == 0);
        close(epoll);
        close(inner);
        close(fd);
        if (kind->change != close_other) close(other);
    }
    current = name;
}
static void epoll_waits(void) { epoll_kinds(0, 0, 0); }
static void epoll_waits_nested(void) { epoll_kinds(0, 0, 1); }
static void epoll_waits_added(void) { epoll_kinds(0, 0, 2); }
static void epoll_polled(void) { epoll_kinds(0, 1, 0); }
static void epoll_polled_nested(void) { epoll_kinds(0, 1, 1); }
static void epoll_polled_added(void) { epoll_kinds(0, 1, 2); }

static void network_epolls(void) {
    for (int how = 0; how < 2; how++)
        for (int where = 0; where < 3; where++) epoll_kinds(1, how, where);
}

/* What an epoll has to report while its waiter is stopped is not lost. */
static void epoll_stopped(void) {
    int ends[2], status;
    CHECK(pipe(ends) == 0);
    pid_t child = fork();
    CHECK(child >= 0);
    if (child == 0) {
        struct epoll_event event;
        int epoll = epoll_create1(0);
        add(epoll, ends[0], EPOLLIN);
        _exit(epoll_wait(epoll, &event, 1, -1) == 1 ? 0 : 1);
    }
    usleep(40000);
    CHECK(kill(child, SIGSTOP) == 0);
    CHECK(waitpid(child, &status, WUNTRACED) == child && WIFSTOPPED(status));
    CHECK(write(ends[1], "x", 1) == 1);
    usleep(20000);
    CHECK(kill(child, SIGCONT) == 0);
    CHECK(waitpid(child, &status, 0) == child && WIFEXITED(status) && WEXITSTATUS(status) == 0);
    close(ends[0]);
    close(ends[1]);
}

/* Sound that is thrown away makes room at once. Played, half of it would take
 * four seconds. */
static void sound_reset(void) {
    static char silence[4096];
    int fd = open("/dev/dsp", O_WRONLY), fragments = 2 << 16 | 15, format = AFMT_U8, channels = 1, rate = 8000;
    CHECK(fd >= 0 && ioctl(fd, SNDCTL_DSP_SETFRAGMENT, &fragments) == 0);
    CHECK(ioctl(fd, SNDCTL_DSP_SETFMT, &format) == 0 && ioctl(fd, SNDCTL_DSP_CHANNELS, &channels) == 0);
    CHECK(ioctl(fd, SNDCTL_DSP_SPEED, &rate) == 0 && ioctl(fd, SNDCTL_DSP_NONBLOCK, 0) == 0);
    for (int how = 0; how < 3; how++) {
        struct call call;
        int epoll = epoll_create1(0);
        while (write(fd, silence, sizeof silence) > 0) {}
        CHECK(errno == EAGAIN);
        add(epoll, fd, EPOLLOUT);
        if (how == 0) start(&call, epoll, call_epoll);
        else watch(&call, how == 1 ? epoll : fd, how == 1 ? POLLIN : POLLOUT);
        CHECK(ioctl(fd, SNDCTL_DSP_RESET, 0) == 0);
        finish(&call);
        CHECK(call.result == 1 && call.took < 2000);
        close(epoll);
    }
    close(fd);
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
    { "transfer-terminal-full", terminal_full },
    { "transfer-terminal-closed", terminal_full_closed },
    { "transfer-signal-terminal", terminal_full_signal },
    { "transfer-sound", sound },
    { "transfer-timeout", socket_timeout },
    { "transfer-signal", signal_ends },
    { "transfer-restart", signal_restarts },
    { "transfer-cancel", cancelled },
    { "transfer-stopped", stopped },
    { "long-pipe", long_pipes },
    { "long-stream", long_streams },
    { "long-descriptors", long_descriptors },
    { "long-signal", long_signal },
    { "long-closed", long_closed },
    { "long-timeout", long_timeout },
    { "long-stopped", long_stopped },
    { "long-nonblocking", long_nonblocking },
    { "connection-accept", accepts },
    { "connection-process", accepts_from_process },
    { "connection-timeout", accept_timeout },
    { "copy-file", copies_to_pipe },
    { "copy-from-empty-pipe", copies_from_empty_pipe },
    { "copy-to-full-pipe", copies_to_full_pipe },
    { "queue-received", message_received },
    { "queue-sent", message_sent },
    { "queue-timeout", message_queue_timeout },
    { "queue-notice", message_queue_notice },
    { "sysv-received", sysv_received },
    { "sysv-sent", sysv_sent },
    { "sysv-grown", sysv_grown },
    { "sysv-removed", sysv_removed },
    { "semaphore-taken", semaphore_taken },
    { "semaphore-zero", semaphore_zero },
    { "semaphore-set", semaphores_set },
    { "semaphore-refused", semaphore_refused },
    { "semaphore-removed", semaphores_removed },
    { "poll-pipe", poll_pipe },
    { "poll-hangup", poll_hangup },
    { "poll-room", poll_room },
    { "poll-listener", poll_listener },
    { "poll-datagram", poll_datagram },
    { "poll-eventfd", poll_event },
    { "poll-timerfd", poll_timer },
    { "poll-terminal", poll_terminal },
    { "poll-terminal-room", poll_terminal_room },
    { "poll-epoll", poll_epoll },
    { "poll-added", poll_epoll_added },
    { "epoll-waits", epoll_waits },
    { "epoll-nested", epoll_waits_nested },
    { "epoll-added", epoll_waits_added },
    { "epoll-polled", epoll_polled },
    { "epoll-polled-nested", epoll_polled_nested },
    { "epoll-polled-added", epoll_polled_added },
    { "epoll-stopped", epoll_stopped },
    { "network-epolls", network_epolls },
    { "poll-shutdown", poll_shutdown },
    { "poll-timeout", poll_time },
    { "poll-cancel", poll_cancel },
    { "ppoll-signal", ppoll_signal },
    { "ppoll-ready", ppoll_ready },
    { "select-ready", select_ready },
    { "select-timeout", select_time },
    { "pselect-signal", pselect_signal },
    { "pselect-ready", pselect_ready },
    { "open-reader", open_reads },
    { "open-writer", open_writes },
    { "open-cancel", open_cancelled },
    { "timer-repeats", timer_repeats },
    { "timer-alarm", timer_alarm },
    { "timer-overrun", timer_overrun },
    { "timer-absolute", timer_absolute },
    { "timer-silent", timer_silent },
    { "timer-ends", timer_ends },
    { "timer-interrupts", timer_interrupts },
    { "sound-ends", sound_ends },
    { "sound-reset", sound_reset },
    { "random-bytes", random_bytes },
    { "random-interrupted", random_interrupted },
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
        long long began = now_ms();
        cases[i].run();
        /* Something else came to its help. */
        CHECK(now_ms() - began < 12000);
        printf("ok %s\n", current);
        fflush(stdout);
    }
    puts("PASS");
    return 0;
}
