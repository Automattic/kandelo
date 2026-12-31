/* WHY C: these are the calls a C program makes, with musl's own structures.
 *
 * A group with no page left. A call whose result must go to a page that fork
 * shares cannot have it, and says ENOMEM before it does anything: the bytes
 * stay in the pipe, the child stays unreaped, the signal pending. Once
 * another program gives pages back, the same calls succeed. A store of the
 * program itself has no error to return, so it ends the program. That is also
 * so for calls whose result the C library copies, such as pipe and
 * clock_gettime. */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <stdio.h>
#include <string.h>
#include <sys/epoll.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/socket.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

enum { PAGE = 65536, READ, WAIT, SIGNAL, EPOLL, RECEIVE, STORE, PAGES };
#define CHECK(e) do { if (!(e)) { fprintf(stderr, "FAIL line=%d errno=%d: %s\n", __LINE__, errno, #e); _exit(1); } } while (0)

static int data[2], datagrams[2], edges;
static sigset_t usr1;

static void hear(int fd) { char byte = 0; CHECK(read(fd, &byte, 1) == 1); }
static void tell(int fd) { CHECK(write(fd, "x", 1) == 1); }

/* Make each call, and with `enough` room check that it had not happened
 * before. `at` is where results go. */
static void calls(unsigned char *at, int enough, pid_t child) {
    const struct timespec none = { 0, 0 };
    /* Whether the call does what it should, or refuses for want of a page. */
#define EITHER(call, done) do { errno = 0; long value = (long)(call); \
        if (enough) CHECK(done); else CHECK(value == -1 && errno == ENOMEM); (void)value; } while (0)
    unsigned char *to = at + READ * PAGE;
    EITHER(read(data[0], to, 5), value == 5 && memcmp(to, "hello", 5) == 0);
    int left = -1;
    CHECK(ioctl(data[0], FIONREAD, &left) == 0 && left == (enough ? 0 : 5));

    int *status = (int *)(at + WAIT * PAGE);
    EITHER(waitpid(child, status, 0), value == child && WIFEXITED(*status) && WEXITSTATUS(*status) == 41);

    siginfo_t *info = (siginfo_t *)(at + SIGNAL * PAGE);
    EITHER(sigtimedwait(&usr1, info, &none), value == SIGUSR1 && info->si_signo == SIGUSR1);

    struct epoll_event *event = (struct epoll_event *)(at + EPOLL * PAGE);
    EITHER(epoll_wait(edges, event, 1, 0), value == 1 && event->data.u64 == 0x1234);

    to = at + RECEIVE * PAGE;
    EITHER(recv(datagrams[1], to, 8, 0), value == 8 && memcmp(to, "datagram", 8) == 0);
}

static void prepare(void) {
    struct epoll_event event = { .events = EPOLLIN | EPOLLET, .data.u64 = 0x1234 };
    CHECK(pipe(data) == 0 && write(data[1], "hello", 5) == 5);
    CHECK(socketpair(AF_UNIX, SOCK_DGRAM, 0, datagrams) == 0 && send(datagrams[0], "datagram", 8, 0) == 8);
    edges = epoll_create1(0);
    int always[2];
    CHECK(edges >= 0 && pipe(always) == 0 && write(always[1], "e", 1) == 1);
    CHECK(epoll_ctl(edges, EPOLL_CTL_ADD, always[0], &event) == 0);
    CHECK(raise(SIGUSR1) == 0);
}
static pid_t ended(void) {
    pid_t child = fork();
    CHECK(child >= 0);
    if (child == 0) _exit(41);
    siginfo_t info;
    CHECK(waitid(P_PID, child, &info, WEXITED | WNOWAIT) == 0 && info.si_pid == child);
    return child;
}

int main(void) {
    int to_filler[2], from_filler[2], to_victim[2], from_victim[2];
    CHECK(pipe(to_filler) == 0 && pipe(from_filler) == 0 && pipe(to_victim) == 0 && pipe(from_victim) == 0);
    sigemptyset(&usr1);
    sigaddset(&usr1, SIGUSR1);
    CHECK(sigprocmask(SIG_BLOCK, &usr1, NULL) == 0);
    unsigned char *at = mmap(NULL, 2 * PAGES * PAGE, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    CHECK(at != MAP_FAILED);
    unsigned char *spare = at + PAGES * PAGE;
    memset(at, 'P', 2 * PAGES * PAGE);

    pid_t victim = fork();
    CHECK(victim >= 0);
    if (victim == 0) {
        tell(from_victim[1]);
        hear(to_victim[0]);
        at[STORE * PAGE] = 'V';
        _exit(0);
    }
    pid_t filler = fork();
    CHECK(filler >= 0);
    if (filler == 0) {
        static unsigned char *taken[4096];
        int count = 0;
        memset(taken, 0, sizeof taken);
        tell(from_filler[1]);
        hear(to_filler[0]);
        while (count < 4096) {
            unsigned char *page = mmap(NULL, PAGE, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
            if (page == MAP_FAILED) break;
            taken[count++] = page;
        }
        CHECK(count < 4096 && errno == ENOMEM);
        tell(from_filler[1]);
        hear(to_filler[0]);
        while (count) CHECK(munmap(taken[--count], PAGE) == 0);
        tell(from_filler[1]);
        hear(to_filler[0]);
        for (int i = READ * PAGE; i < PAGES * PAGE; i += 509) CHECK(at[i] == 'P');
        _exit(42);
    }
    hear(from_victim[0]);
    hear(from_filler[0]);
    /* All of this on pages of its own first, so that later only the results
     * need any: the stack and the C library's own data are shared too. */
    prepare();
    memset(spare, 's', PAGES * PAGE);
    calls(spare, 1, ended());
    CHECK(close(data[0]) == 0 && close(data[1]) == 0 && close(datagrams[0]) == 0 && close(datagrams[1]) == 0 && close(edges) == 0);
    pid_t child = ended();
    prepare();

    tell(to_filler[1]);
    hear(from_filler[0]);
    calls(at, 0, child);
    for (int i = READ * PAGE; i < PAGES * PAGE; i += 509) CHECK(at[i] == 'P');
    tell(to_victim[1]);
    int status = 0;
    CHECK(waitpid(victim, &status, 0) == victim);
    CHECK(WIFSIGNALED(status));
    int signal = WTERMSIG(status);

    tell(to_filler[1]);
    hear(from_filler[0]);
    calls(at, 1, child);
    tell(to_filler[1]);
    CHECK(waitpid(filler, &status, 0) == filler);
    CHECK(WIFEXITED(status) && WEXITSTATUS(status) == 42);
    printf("grouped-sdk-copy-on-write-full PASS signal %d\n", signal);
    return 0;
}
