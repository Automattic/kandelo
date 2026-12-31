/* WHY C: these are the calls a C program makes, with musl's own structures.
 *
 * Every kind of result that the kernel writes, into pages that fork shares
 * and that no program has written since: a caller must see the result, and
 * the other process must not. The parent makes all the calls first, while it
 * shares each page with the child, and then the child makes them.
 *
 * A probe may prepare its page before fork (`before`), for a call that also
 * reads what is there. After that only the kernel writes the page: a store
 * by the program would make the page private and prove nothing. */
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <netinet/in.h>
#include <poll.h>
#include <pthread.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/epoll.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/msg.h>
#include <sys/random.h>
#include <sys/resource.h>
#include <sys/select.h>
#include <sys/sendfile.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/statfs.h>
#include <sys/syscall.h>
#include <sys/time.h>
#include <sys/times.h>
#include <sys/uio.h>
#include <sys/un.h>
#include <sys/utsname.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

enum { PAGE = 65536, FILL = 0x5a };
#define OK(e) do { if (!(e)) { fprintf(stderr, "FAIL line=%d errno=%d: %s\n", __LINE__, errno, #e); return 1; } } while (0)

/* Made before fork, and left alone by both processes. */
static int ready, idle, file, listener, datagrams[2], epoll;
static struct sockaddr_un address = { .sun_family = AF_UNIX, .sun_path = "/tmp/results-listener" };

static int with_pipe(int fds[2], const char *text) {
    OK(pipe(fds) == 0);
    OK(write(fds[1], text, strlen(text)) == (ssize_t)strlen(text));
    return 0;
}
static int end_pipe(int fds[2]) { OK(close(fds[0]) == 0 && close(fds[1]) == 0); return 0; }

static int do_read(unsigned char *at) {
    int fds[2];
    if (with_pipe(fds, "hello")) return 1;
    OK(read(fds[0], at + 3, 5) == 5 && memcmp(at + 3, "hello", 5) == 0);
    return end_pipe(fds);
}
static int do_read_over_two_pages(unsigned char *at) {
    int fds[2];
    if (with_pipe(fds, "hello")) return 1;
    OK(read(fds[0], at + PAGE - 2, 5) == 5 && memcmp(at + PAGE - 2, "hello", 5) == 0);
    return end_pipe(fds);
}
static int do_readv(unsigned char *at) {
    int fds[2];
    if (with_pipe(fds, "hello")) return 1;
    struct iovec parts[] = { { at, 2 }, { at + PAGE, 3 } };
    OK(readv(fds[0], parts, 2) == 5 && memcmp(at, "he", 2) == 0 && memcmp(at + PAGE, "llo", 3) == 0);
    return end_pipe(fds);
}
static int do_pread(unsigned char *at) { OK(pread(file, at, 4, 2) == 4 && memcmp(at, "le f", 4) == 0); return 0; }
static int do_getrandom(unsigned char *at) {
    OK(getrandom(at, 64, 0) == 64);
    int same = 0;
    for (int i = 0; i < 64; i++) same += at[i] == FILL;
    OK(same < 32);
    return 0;
}
static int do_pipe(unsigned char *at) { int *fds = (int *)at; OK(pipe2(fds, O_CLOEXEC) == 0 && fds[0] != fds[1]); return end_pipe(fds); }
static int do_socketpair(unsigned char *at) {
    int *fds = (int *)at;
    OK(socketpair(AF_UNIX, SOCK_STREAM, 0, fds) == 0 && fds[0] != fds[1]);
    return end_pipe(fds);
}
static int do_stat(unsigned char *at) {
    struct stat *one = (struct stat *)at, *other = one + 1;
    OK(fstat(file, one) == 0 && S_ISREG(one->st_mode) && one->st_size == 13);
    OK(stat("/tmp", other) == 0 && S_ISDIR(other->st_mode));
    return 0;
}
static int do_statfs(unsigned char *at) { OK(statfs("/tmp", (struct statfs *)at) == 0 && ((struct statfs *)at)->f_bsize != 0x5a5a5a5a); return 0; }
static int do_uname(unsigned char *at) { OK(uname((struct utsname *)at) == 0 && at[0] != FILL); return 0; }
static int do_getcwd(unsigned char *at) { OK(getcwd((char *)at, 64) && at[0] == '/'); return 0; }
static int do_readlink(unsigned char *at) { OK(readlink("/tmp/results-link", (char *)at, 64) == 6 && memcmp(at, "target", 6) == 0); return 0; }
static int do_getdents(unsigned char *at) {
    int directory = open("/tmp", O_RDONLY | O_DIRECTORY);
    OK(directory >= 0);
    OK(syscall(SYS_getdents64, directory, at, 1024) > 0 && ((struct dirent *)at)->d_reclen < 1024);
    OK(close(directory) == 0);
    return 0;
}
static int do_clock(unsigned char *at) {
    struct timespec *time = (struct timespec *)at;
    OK(clock_gettime(CLOCK_MONOTONIC, time) == 0 && time->tv_nsec < 1000000000);
    OK(clock_getres(CLOCK_MONOTONIC, time + 1) == 0 && time[1].tv_sec == 0);
    return 0;
}
static int do_usage(unsigned char *at) {
    OK(times((struct tms *)at) != (clock_t)-1 && ((struct tms *)at)->tms_cutime >= 0);
    struct rusage *usage = (struct rusage *)(at + PAGE);
    OK(getrusage(RUSAGE_SELF, usage) == 0 && usage->ru_utime.tv_usec < 1000000);
    return 0;
}
static int do_limit(unsigned char *at) {
    OK(getrlimit(RLIMIT_NOFILE, (struct rlimit *)at) == 0 && ((struct rlimit *)at)->rlim_cur < 10000000);
    return 0;
}
static void before_poll(unsigned char *at) { *(struct pollfd *)at = (struct pollfd){ .fd = ready, .events = POLLIN }; }
static int do_poll(unsigned char *at) { OK(poll((struct pollfd *)at, 1, 0) == 1 && ((struct pollfd *)at)->revents == POLLIN); return 0; }
static void before_select(unsigned char *at) {
    fd_set *set = (fd_set *)at;
    FD_ZERO(set);
    FD_SET(ready, set);
    FD_SET(idle, set);
}
static int highest(void) { return (ready > idle ? ready : idle) + 1; }
static int do_select(unsigned char *at) {
    struct timeval none = { 0, 0 };
    fd_set *set = (fd_set *)at;
    OK(select(highest(), set, NULL, NULL, &none) == 1 && FD_ISSET(ready, set) && !FD_ISSET(idle, set));
    return 0;
}
static int do_pselect(unsigned char *at) {
    struct timespec none = { 0, 0 };
    fd_set *set = (fd_set *)at;
    OK(pselect(highest(), set, NULL, NULL, &none, NULL) == 1 && FD_ISSET(ready, set) && !FD_ISSET(idle, set));
    return 0;
}
static int do_epoll(unsigned char *at) {
    struct epoll_event *event = (struct epoll_event *)at;
    OK(epoll_wait(epoll, event, 1, 0) == 1 && event->events == EPOLLIN && event->data.u64 == 0x1234);
    return 0;
}
/* These wait first, so the kernel answers them later. */
static void *write_later(void *argument) {
    struct timespec pause = { 0, 10 * 1000 * 1000 };
    nanosleep(&pause, NULL);
    if (write(*(int *)argument, "later", 5) != 5) _exit(9);
    return NULL;
}
static int later(int fds[2], pthread_t *thread) {
    OK(pipe(fds) == 0);
    OK((errno = pthread_create(thread, NULL, write_later, &fds[1])) == 0);
    return 0;
}
static int do_blocked_read(unsigned char *at) {
    int fds[2];
    pthread_t thread;
    if (later(fds, &thread)) return 1;
    OK(read(fds[0], at, 5) == 5 && memcmp(at, "later", 5) == 0);
    OK(pthread_join(thread, NULL) == 0);
    return end_pipe(fds);
}
static int do_blocked_epoll(unsigned char *at) {
    int fds[2], set = epoll_create1(0);
    pthread_t thread;
    if (later(fds, &thread)) return 1;
    struct epoll_event wanted = { .events = EPOLLIN, .data.u64 = 77 }, *event = (struct epoll_event *)at;
    OK(set >= 0 && epoll_ctl(set, EPOLL_CTL_ADD, fds[0], &wanted) == 0);
    OK(epoll_wait(set, event, 1, -1) == 1 && event->events == EPOLLIN && event->data.u64 == 77);
    OK(pthread_join(thread, NULL) == 0 && close(set) == 0);
    return end_pipe(fds);
}
static int do_blocked_wait(unsigned char *at) {
    pid_t child = fork();
    OK(child >= 0);
    if (child == 0) {
        struct timespec pause = { 0, 10 * 1000 * 1000 };
        nanosleep(&pause, NULL);
        _exit(31);
    }
    int *status = (int *)at;
    OK(waitpid(child, status, 0) == child && WIFEXITED(*status) && WEXITSTATUS(*status) == 31);
    return 0;
}
static int do_wait4(unsigned char *at) {
    pid_t child = fork();
    OK(child >= 0);
    if (child == 0) _exit(32);
    int *status = (int *)at;
    struct rusage *usage = (struct rusage *)(at + PAGE);
    OK(wait4(child, status, 0, usage) == child && WEXITSTATUS(*status) == 32 && usage->ru_utime.tv_usec < 1000000);
    return 0;
}
static int do_waitid(unsigned char *at) {
    pid_t child = fork();
    OK(child >= 0);
    if (child == 0) _exit(33);
    siginfo_t *info = (siginfo_t *)at;
    OK(waitid(P_PID, child, info, WEXITED) == 0 && info->si_pid == child && info->si_status == 33);
    return 0;
}
static int do_signal_sets(unsigned char *at) {
    sigset_t one, *old = (sigset_t *)at, *pending = old + 1;
    siginfo_t *info = (siginfo_t *)(at + PAGE);
    struct timespec none = { 0, 0 };
    sigemptyset(&one);
    sigaddset(&one, SIGUSR1);
    OK(sigprocmask(SIG_BLOCK, &one, old) == 0 && !sigismember(old, SIGUSR1));
    OK(raise(SIGUSR1) == 0);
    OK(sigpending(pending) == 0 && sigismember(pending, SIGUSR1) == 1);
    OK(sigtimedwait(&one, info, &none) == SIGUSR1 && info->si_signo == SIGUSR1);
    OK(sigprocmask(SIG_SETMASK, old, NULL) == 0);
    return 0;
}
static int do_sigaltstack(unsigned char *at) { OK(sigaltstack(NULL, (stack_t *)at) == 0 && ((stack_t *)at)->ss_flags == SS_DISABLE); return 0; }
static int do_itimer(unsigned char *at) {
    struct itimerval *left = (struct itimerval *)at;
    OK(getitimer(ITIMER_REAL, left) == 0 && left->it_value.tv_sec == 0 && left->it_value.tv_usec == 0);
    return 0;
}
static int do_timer(unsigned char *at) {
    timer_t timer;
    struct sigevent none = { .sigev_notify = SIGEV_NONE };
    OK(timer_create(CLOCK_MONOTONIC, &none, &timer) == 0);
    struct itimerspec *left = (struct itimerspec *)at;
    OK(timer_gettime(timer, left) == 0 && left->it_value.tv_sec == 0 && left->it_value.tv_nsec == 0);
    OK(timer_delete(timer) == 0);
    return 0;
}
/* The message header is in one page, and what it points to in the next. */
static void before_recvmsg(unsigned char *at) {
    struct iovec *part = (struct iovec *)(at + 128);
    *part = (struct iovec){ at + PAGE, 16 };
    *(struct msghdr *)at = (struct msghdr){ .msg_iov = part, .msg_iovlen = 1,
        .msg_control = at + PAGE + 64, .msg_controllen = CMSG_SPACE(sizeof(int)), .msg_flags = 0x5a };
}
static int do_recvmsg(unsigned char *at) {
    union { struct cmsghdr header; char bytes[CMSG_SPACE(sizeof(int))]; } control = { 0 };
    struct iovec part = { "message", 7 };
    struct msghdr out = { .msg_iov = &part, .msg_iovlen = 1, .msg_control = &control, .msg_controllen = sizeof control };
    struct cmsghdr *header = CMSG_FIRSTHDR(&out);
    header->cmsg_level = SOL_SOCKET;
    header->cmsg_type = SCM_RIGHTS;
    header->cmsg_len = CMSG_LEN(sizeof(int));
    memcpy(CMSG_DATA(header), &file, sizeof(int));
    OK(sendmsg(datagrams[0], &out, 0) == 7);
    struct msghdr *in = (struct msghdr *)at;
    OK(recvmsg(datagrams[1], in, 0) == 7 && memcmp(at + PAGE, "message", 7) == 0);
    OK(in->msg_flags == 0);
    int received;
    struct cmsghdr *passed = CMSG_FIRSTHDR(in);
    OK(passed && passed->cmsg_type == SCM_RIGHTS);
    memcpy(&received, CMSG_DATA(passed), sizeof received);
    OK(received != file && close(received) == 0);
    return 0;
}
static void before_address(unsigned char *at) { *(socklen_t *)at = sizeof(struct sockaddr_storage); }
static int do_getsockname(unsigned char *at) {
    struct sockaddr_un *name = (struct sockaddr_un *)(at + PAGE);
    OK(getsockname(listener, (struct sockaddr *)name, (socklen_t *)at) == 0);
    OK(name->sun_family == AF_UNIX && strcmp(name->sun_path, address.sun_path) == 0 && *(socklen_t *)at <= sizeof *name);
    return 0;
}
static int do_accept(unsigned char *at) {
    int client = socket(AF_UNIX, SOCK_STREAM, 0);
    OK(client >= 0 && connect(client, (struct sockaddr *)&address, sizeof address) == 0);
    int server = accept(listener, (struct sockaddr *)(at + PAGE), (socklen_t *)at);
    OK(server >= 0 && *(socklen_t *)at < sizeof(struct sockaddr_storage));
    OK(close(client) == 0 && close(server) == 0);
    return 0;
}
static int do_recvfrom(unsigned char *at) {
    struct sockaddr_in to = { .sin_family = AF_INET, .sin_addr.s_addr = htonl(INADDR_LOOPBACK) };
    socklen_t length = sizeof to;
    int socket_ = socket(AF_INET, SOCK_DGRAM, 0);
    OK(socket_ >= 0 && bind(socket_, (struct sockaddr *)&to, sizeof to) == 0);
    OK(getsockname(socket_, (struct sockaddr *)&to, &length) == 0);
    OK(sendto(socket_, "datagram", 8, 0, (struct sockaddr *)&to, sizeof to) == 8);
    struct sockaddr_in *from = (struct sockaddr_in *)(at + 64);
    OK(recvfrom(socket_, at + PAGE, 8, 0, (struct sockaddr *)from, (socklen_t *)at) == 8);
    OK(memcmp(at + PAGE, "datagram", 8) == 0 && from->sin_port == to.sin_port && *(socklen_t *)at == sizeof to);
    OK(close(socket_) == 0);
    return 0;
}
static int do_getsockopt(unsigned char *at) {
    int *type = (int *)(at + PAGE);
    OK(getsockopt(datagrams[0], SOL_SOCKET, SO_TYPE, type, (socklen_t *)at) == 0 && *type == SOCK_DGRAM && *(socklen_t *)at == sizeof(int));
    return 0;
}
static int do_ioctl(unsigned char *at) { OK(ioctl(ready, FIONREAD, at) == 0 && *(int *)at == 1); return 0; }
static void before_getlk(unsigned char *at) { *(struct flock *)at = (struct flock){ .l_type = F_WRLCK, .l_whence = SEEK_SET, .l_len = 1 }; }
static int do_getlk(unsigned char *at) { OK(fcntl(file, F_GETLK, at) == 0 && ((struct flock *)at)->l_type == F_UNLCK); return 0; }
static void before_offset(unsigned char *at) { *(off_t *)at = 2; }
static int do_sendfile(unsigned char *at) {
    int fds[2];
    char bytes[4];
    OK(pipe(fds) == 0);
    OK(sendfile(fds[1], file, (off_t *)at, 4) == 4 && *(off_t *)at == 6);
    OK(read(fds[0], bytes, 4) == 4 && memcmp(bytes, "le f", 4) == 0);
    return end_pipe(fds);
}
static int do_message_queue(unsigned char *at) {
    struct { long type; char text[8]; } out = { 3, "queued" };
    int queue = msgget(IPC_PRIVATE, 0600);
    OK(queue >= 0 && msgsnd(queue, &out, sizeof out.text, 0) == 0);
    struct msqid_ds *state = (struct msqid_ds *)(at + PAGE);
    OK(msgctl(queue, IPC_STAT, state) == 0 && state->msg_qnum == 1);
    OK(msgrcv(queue, at, sizeof out.text, 0, 0) == sizeof out.text && memcmp(at, &out, sizeof out) == 0);
    OK(msgctl(queue, IPC_RMID, NULL) == 0);
    return 0;
}
static int do_map_fixed(unsigned char *at) {
    OK(mmap(at + PAGE, PAGE, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED, -1, 0) == at + PAGE);
    for (int i = 0; i < PAGE; i += 511) OK(at[PAGE + i] == 0);
    return 0;
}
static int do_map_file(unsigned char *at) {
    OK(mmap(at, PAGE, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_FIXED, file, 0) == at && memcmp(at, "file for all\n", 13) == 0);
    return 0;
}

static const struct { const char *name; int (*run)(unsigned char *); void (*before)(unsigned char *); } probes[] = {
    { "read", do_read }, { "read over two pages", do_read_over_two_pages }, { "readv", do_readv }, { "pread", do_pread },
    { "getrandom", do_getrandom }, { "pipe", do_pipe }, { "socketpair", do_socketpair }, { "stat", do_stat },
    { "statfs", do_statfs }, { "uname", do_uname }, { "getcwd", do_getcwd }, { "readlink", do_readlink },
    { "getdents", do_getdents }, { "clocks", do_clock }, { "usage", do_usage }, { "getrlimit", do_limit },
    { "poll", do_poll, before_poll }, { "select", do_select, before_select }, { "pselect", do_pselect, before_select },
    { "epoll_wait", do_epoll }, { "a read that waits", do_blocked_read }, { "an epoll_wait that waits", do_blocked_epoll },
    { "a waitpid that waits", do_blocked_wait }, { "wait4", do_wait4 }, { "waitid", do_waitid },
    { "signal sets", do_signal_sets }, { "sigaltstack", do_sigaltstack }, { "getitimer", do_itimer }, { "timer_gettime", do_timer },
    { "recvmsg", do_recvmsg, before_recvmsg }, { "getsockname", do_getsockname, before_address }, { "accept", do_accept, before_address },
    { "recvfrom", do_recvfrom, before_address }, { "getsockopt", do_getsockopt, before_address }, { "ioctl", do_ioctl },
    { "fcntl", do_getlk, before_getlk }, { "sendfile", do_sendfile, before_offset }, { "msgrcv", do_message_queue },
    { "mmap over it", do_map_fixed }, { "mmap of a file over it", do_map_file },
};
enum { PROBES = sizeof probes / sizeof *probes, SPAN = 2 * PAGE };

static int run_all(const char *who, unsigned char *pages) {
    int failed = 0;
    for (int probe = 0; probe < PROBES; probe++) {
        if (!probes[probe].run(pages + probe * SPAN)) continue;
        fprintf(stderr, "%s: %s\n", who, probes[probe].name);
        failed = 1;
    }
    return failed;
}
static int same(const char *who, const unsigned char *pages, const unsigned char *expected) {
    int failed = 0;
    for (int probe = 0; probe < PROBES; probe++) {
        if (memcmp(pages + probe * SPAN, expected + probe * SPAN, SPAN) == 0) continue;
        fprintf(stderr, "%s sees what the other's %s wrote\n", who, probes[probe].name);
        failed = 1;
    }
    return failed;
}

int main(void) {
    int fds[2], go[2];
    if (with_pipe(fds, "r")) return 1;
    ready = fds[0];
    OK(pipe(fds) == 0);
    idle = fds[0];
    file = open("/tmp/results-file", O_RDWR | O_CREAT | O_TRUNC, 0600);
    OK(file >= 0 && write(file, "file for all\n", 13) == 13);
    OK(symlink("target", "/tmp/results-link") == 0);
    listener = socket(AF_UNIX, SOCK_STREAM, 0);
    OK(listener >= 0 && bind(listener, (struct sockaddr *)&address, sizeof address) == 0 && listen(listener, 4) == 0);
    OK(socketpair(AF_UNIX, SOCK_DGRAM, 0, datagrams) == 0);
    epoll = epoll_create1(0);
    struct epoll_event event = { .events = EPOLLIN, .data.u64 = 0x1234 };
    OK(epoll >= 0 && epoll_ctl(epoll, EPOLL_CTL_ADD, ready, &event) == 0);
    OK(pipe(go) == 0);

    unsigned char *pages = mmap(NULL, PROBES * SPAN, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    unsigned char *expected = mmap(NULL, PROBES * SPAN, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    OK(pages != MAP_FAILED && expected != MAP_FAILED);
    memset(pages, FILL, PROBES * SPAN);
    for (int probe = 0; probe < PROBES; probe++) if (probes[probe].before) probes[probe].before(pages + probe * SPAN);
    memcpy(expected, pages, PROBES * SPAN);

    fflush(NULL);
    pid_t child = fork();
    OK(child >= 0);
    if (child == 0) {
        char byte;
        if (read(go[0], &byte, 1) != 1) _exit(1);
        if (same("the child", pages, expected)) _exit(2);
        _exit(run_all("child", pages) ? 3 : 0);
    }
    if (run_all("parent", pages)) return 1;
    memcpy(expected, pages, PROBES * SPAN);
    OK(write(go[1], "g", 1) == 1);
    int status;
    OK(waitpid(child, &status, 0) == child);
    OK(WIFEXITED(status) && WEXITSTATUS(status) == 0);
    if (same("the parent", pages, expected)) return 1;
    printf("grouped-sdk-copy-on-write-results PASS %d\n", PROBES);
    return 0;
}
