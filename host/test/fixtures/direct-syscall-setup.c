/*
 * The calls a program makes as it starts, and a shell before each command:
 * duplicating descriptors, pipes, signal actions, identity, names, metadata
 * and memory, through the in-thread kernel (docs/in-thread-kernel.md).
 *
 * Prints "ok" when every check passes. "bench" prints latencies instead.
 *
 * WHY C: the test exercises these calls as C programs make them, through
 * musl and its syscall glue.
 */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <sched.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/eventfd.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/prctl.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/utsname.h>
#include <sys/wait.h>
#include <termios.h>
#include <time.h>
#include <unistd.h>

#define CHECK(cond)                                                         \
    do {                                                                    \
        if (!(cond)) {                                                      \
            fprintf(stderr, "FAIL line %d: %s (errno %d)\n", __LINE__, #cond, errno); \
            _exit(1);                                                       \
        }                                                                   \
    } while (0)
#define FAILS(call, error) CHECK((errno = 0, (call) == -1) && errno == (error))

enum { ROUNDS = 100 };

/* ---- Descriptors. ---- */

static void pass(int from, int to)
{
    char byte = 'a', got = 0;
    CHECK(write(to, &byte, 1) == 1 && read(from, &got, 1) == 1 && got == 'a');
}

static void duplicates(void)
{
    int fds[2], other[2];
    CHECK(pipe(fds) == 0);
    for (int i = 0; i < ROUNDS; i++) {
        int copy = dup(fds[1]);
        CHECK(copy > fds[1]);
        pass(fds[0], copy);
        CHECK(dup2(fds[1], copy) == copy && dup3(fds[1], copy, O_CLOEXEC) == copy);
        CHECK(fcntl(copy, F_GETFD) == FD_CLOEXEC);
        pass(fds[0], copy);
        int high = fcntl(copy, F_DUPFD, 40);
        CHECK(high >= 40 && fcntl(high, F_GETFD) == 0);
        int kept = fcntl(copy, F_DUPFD_CLOEXEC, high);
        CHECK(kept > high && fcntl(kept, F_GETFD) == FD_CLOEXEC);
        pass(fds[0], kept);
        /* Copies share the description's flags, not the descriptor's. */
        CHECK(fcntl(kept, F_SETFL, O_NONBLOCK) == 0 && fcntl(fds[1], F_GETFL) & O_NONBLOCK);
        CHECK(fcntl(fds[1], F_SETFL, 0) == 0);
        CHECK(close(copy) == 0 && close(high) == 0 && close(kept) == 0);
    }

    /* dup2 closes what the number named: the reader then sees the end. */
    CHECK(pipe2(other, O_CLOEXEC | O_NONBLOCK) == 0);
    CHECK(fcntl(other[0], F_GETFD) == FD_CLOEXEC && fcntl(other[0], F_GETFL) & O_NONBLOCK);
    char byte;
    FAILS(read(other[0], &byte, 1), EAGAIN);
    CHECK(dup2(fds[1], other[1]) == other[1] && read(other[0], &byte, 1) == 0);
    pass(fds[0], other[1]);
    /* To itself: nothing for dup2, an error for dup3. */
    CHECK(dup2(fds[0], fds[0]) == fds[0]);
    FAILS(dup3(fds[0], fds[0], 0), EINVAL);
    /* A bad old descriptor closes nothing. */
    FAILS(dup2(99, other[1]), EBADF);
    pass(fds[0], other[1]);
    FAILS(dup(99), EBADF);
    FAILS(dup2(fds[0], -1), EBADF);
    FAILS(close(99), EBADF);
    FAILS(close(-1), EBADF);
    FAILS(fcntl(fds[0], F_DUPFD, -1), EINVAL);
    CHECK(close(other[0]) == 0 && close(other[1]) == 0);

    /* Standard output is the host's: moving it aside and back, as a shell
     * does for a redirection, keeps it. */
    int saved = fcntl(1, F_DUPFD_CLOEXEC, 10);
    CHECK(saved >= 10 && close(1) == 0 && dup2(fds[1], 1) == 1);
    CHECK(printf("x") == 1 && fflush(stdout) == 0 && read(fds[0], &byte, 1) == 1 && byte == 'x');
    CHECK(dup2(saved, 1) == 1 && close(saved) == 0);

    /* Closing any descriptor of a file drops the process's locks on it. */
    int file = open("/tmp/locked", O_CREAT | O_RDWR, 0600);
    struct flock lock = { .l_type = F_WRLCK, .l_whence = SEEK_SET };
    CHECK(file >= 0 && fcntl(file, F_SETLK, &lock) == 0);
    CHECK(close(dup(file)) == 0);
    pid_t pid = fork();
    CHECK(pid >= 0);
    if (pid == 0) _exit(fcntl(file, F_SETLK, &lock) == 0 ? 0 : 1);
    int status;
    CHECK(waitpid(pid, &status, 0) == pid && status == 0);
    /* A position is shared by copies. */
    CHECK(write(file, "abc", 3) == 3 && lseek(dup(file), 0, SEEK_CUR) == 3);
    CHECK(close(file) == 0 && unlink("/tmp/locked") == 0);
    CHECK(close(fds[0]) == 0 && close(fds[1]) == 0);
}

static void *read_one(void *arg)
{
    char byte = 0;
    CHECK(read(*(int *)arg, &byte, 1) == 1 && byte == 'q');
    return NULL;
}

/* A read asleep keeps the pipe it started on when dup2 reuses its number. */
static void replaced_while_read(void)
{
    int fds[2], other[2];
    CHECK(pipe(fds) == 0 && pipe(other) == 0);
    int fd = dup(fds[0]);
    pthread_t thread;
    CHECK(pthread_create(&thread, NULL, read_one, &fd) == 0);
    struct timespec t = { 0, 20000000 };
    nanosleep(&t, NULL);
    CHECK(dup2(other[0], fd) == fd && write(other[1], "w", 1) == 1);
    nanosleep(&t, NULL);
    CHECK(write(fds[1], "q", 1) == 1 && pthread_join(thread, NULL) == 0);
    CHECK(close(fds[0]) == 0 && close(fds[1]) == 0 && close(other[0]) == 0 && close(other[1]) == 0 && close(fd) == 0);
}

/* ---- Signals. ---- */

static volatile sig_atomic_t caught;
static void on_signal(int number) { caught = number; }

static void actions(void)
{
    struct sigaction new = { .sa_handler = on_signal, .sa_flags = SA_RESTART }, old;
    sigset_t set, none;
    sigaddset(&new.sa_mask, SIGUSR2);
    for (int i = 0; i < ROUNDS; i++) {
        CHECK(sigaction(SIGUSR1, &new, &old) == 0 && old.sa_handler == SIG_DFL);
        CHECK(sigaction(SIGUSR1, NULL, &old) == 0 && old.sa_handler == on_signal);
        CHECK(old.sa_flags & SA_RESTART && sigismember(&old.sa_mask, SIGUSR2) == 1);
        CHECK(signal(SIGUSR1, SIG_DFL) == on_signal);
    }
    FAILS(sigaction(SIGKILL, &new, NULL), EINVAL);
    FAILS(sigaction(99, &new, NULL), EINVAL);

    CHECK(sigaction(SIGUSR1, &new, NULL) == 0 && raise(SIGUSR1) == 0 && caught == SIGUSR1);
    /* Ignoring a signal discards one that is pending. */
    caught = 0;
    sigemptyset(&none);
    sigemptyset(&set);
    sigaddset(&set, SIGUSR1);
    CHECK(sigprocmask(SIG_BLOCK, &set, NULL) == 0 && raise(SIGUSR1) == 0);
    CHECK(sigpending(&set) == 0 && sigismember(&set, SIGUSR1) == 1);
    CHECK(signal(SIGUSR1, SIG_IGN) == on_signal && signal(SIGUSR1, on_signal) == SIG_IGN);
    CHECK(sigpending(&set) == 0 && sigismember(&set, SIGUSR1) == 0);
    CHECK(sigprocmask(SIG_SETMASK, &none, NULL) == 0 && caught == 0);
    /* One pending for a handler installed since runs that one. */
    sigaddset(&set, SIGUSR1);
    CHECK(sigprocmask(SIG_BLOCK, &set, NULL) == 0 && raise(SIGUSR1) == 0);
    new.sa_flags = 0;
    CHECK(sigaction(SIGUSR1, &new, NULL) == 0 && sigprocmask(SIG_SETMASK, &none, NULL) == 0 && caught == SIGUSR1);
    CHECK(signal(SIGUSR1, SIG_DFL) != SIG_ERR);
    /* A child ends by the default action its parent restored. */
    pid_t pid = fork();
    CHECK(pid >= 0);
    if (pid == 0) { raise(SIGUSR1); _exit(0); }
    int status;
    CHECK(waitpid(pid, &status, 0) == pid && WIFSIGNALED(status) && WTERMSIG(status) == SIGUSR1);
}

/* ---- Identity, names and metadata. ---- */

static void *named(void *arg)
{
    char name[16] = "";
    (void)arg;
    CHECK(gettid() != getpid());
    CHECK(prctl(PR_SET_NAME, "a-worker-with-a-long-name") == 0 && prctl(PR_GET_NAME, name) == 0);
    CHECK(strcmp(name, "a-worker-with-a") == 0);
    return NULL;
}

static void identity(void)
{
    pthread_t thread;
    char name[16] = "", cwd[64];
    CHECK(syscall(SYS_gettid) == getpid() && gettid() == getpid() && getpgrp() == getpgid(0) && getsid(0) == getsid(getpid()));
    FAILS(getpgid(999999), ESRCH);
    CHECK(prctl(PR_SET_NAME, "main") == 0);
    CHECK(pthread_create(&thread, NULL, named, NULL) == 0 && pthread_join(thread, NULL) == 0);
    CHECK(prctl(PR_GET_NAME, name) == 0 && strcmp(name, "main") == 0);
    CHECK(getuid() == geteuid() && getgid() == getegid());
    pid_t pid = fork();
    CHECK(pid >= 0);
    if (pid == 0) _exit(setuid(1234) || getuid() == 1234 ? 0 : 1);
    int status;
    CHECK(waitpid(pid, &status, 0) == pid && status == 0);

    mode_t mask = umask(027);
    CHECK(umask(mask) == 027 && umask(mask) == mask);
    struct utsname system;
    CHECK(uname(&system) == 0 && system.sysname[0] && system.machine[0]);
    CHECK(chdir("/tmp") == 0 && getcwd(cwd, sizeof cwd) == cwd && strcmp(cwd, "/tmp") == 0);
    CHECK((errno = 0, getcwd(cwd, 2) == NULL) && errno == ERANGE);
    CHECK(mkdir("gone", 0755) == 0 && chdir("gone") == 0 && rmdir("/tmp/gone") == 0);
    CHECK((errno = 0, getcwd(cwd, sizeof cwd) == NULL) && errno == ENOENT);
    CHECK(chdir("/") == 0);
}

static void metadata(void)
{
    struct stat st, path;
    struct statx x;
    int fds[2];
    CHECK(pipe(fds) == 0 && fstat(fds[0], &st) == 0 && S_ISFIFO(st.st_mode));
    CHECK(close(fds[0]) == 0 && close(fds[1]) == 0);
    CHECK(socketpair(AF_UNIX, SOCK_STREAM, 0, fds) == 0 && fstat(fds[0], &st) == 0 && S_ISSOCK(st.st_mode));
    CHECK(close(fds[0]) == 0 && close(fds[1]) == 0);
    int event = eventfd(0, 0);
    CHECK(event >= 0 && fstat(event, &st) == 0 && (st.st_mode & 0600) == 0600 && close(event) == 0);
    int dir = open("/tmp", O_RDONLY | O_DIRECTORY);
    CHECK(dir >= 0 && fstat(dir, &st) == 0 && S_ISDIR(st.st_mode));
    CHECK(stat("/tmp", &path) == 0 && path.st_ino == st.st_ino && path.st_dev == st.st_dev);
    int file = openat(dir, "sized", O_CREAT | O_RDWR | O_EXCL, 0640);
    CHECK(file >= 0 && write(file, "12345", 5) == 5);
    for (int i = 0; i < ROUNDS; i++) {
        CHECK(statx(dir, "sized", 0, STATX_BASIC_STATS, &x) == 0 && x.stx_size == 5 && S_ISREG(x.stx_mode));
        CHECK(fstat(dir, &st) == 0 && st.st_ino == path.st_ino);
    }
    CHECK(statx(file, "", AT_EMPTY_PATH, STATX_BASIC_STATS, &x) == 0 && x.stx_size == 5);
    CHECK(fstat(file, &st) == 0 && st.st_ino == x.stx_ino && st.st_mode == x.stx_mode);
    FAILS(statx(dir, "missing", 0, STATX_BASIC_STATS, &x), ENOENT);
    FAILS(fstat(99, &st), EBADF);
    /* A named pipe has the metadata of its path. */
    CHECK(mkfifo("/tmp/fifo", 0600) == 0);
    int fifo = open("/tmp/fifo", O_RDWR);
    CHECK(fifo >= 0 && fstat(fifo, &st) == 0 && stat("/tmp/fifo", &path) == 0);
    CHECK(S_ISFIFO(st.st_mode) && st.st_ino == path.st_ino && (st.st_mode & 0777) == 0600);
    CHECK(close(fifo) == 0 && unlink("/tmp/fifo") == 0);
    CHECK(close(file) == 0 && unlinkat(dir, "sized", 0) == 0 && close(dir) == 0);
}

/* ---- Memory. ---- */

#define PAGE 65536
#define MAP(length, flags) mmap(NULL, length, PROT_READ | PROT_WRITE, MAP_ANONYMOUS | (flags), -1, 0)

static int all(const char *bytes, char value, size_t length)
{
    for (size_t i = 0; i < length; i++) if (bytes[i] != value) return 0;
    return 1;
}

static void *map_and_unmap(void *arg)
{
    char mark = (char)(1 + *(int *)arg);
    for (int i = 0; i < ROUNDS; i++) {
        size_t length = (size_t)(1 + (i + mark) % 3) * PAGE;
        char *map = MAP(length, MAP_PRIVATE);
        CHECK(map != MAP_FAILED && all(map, 0, length));
        memset(map, mark, length);
        sched_yield();
        CHECK(all(map, mark, length) && munmap(map, length) == 0);
    }
    return NULL;
}

static void memory(void)
{
    /* Reused addresses read as zeroes, to the end of the last page. */
    char *room = MAP(16 * PAGE, MAP_PRIVATE), *map;
    CHECK(room != MAP_FAILED);
    memset(room, 1, 16 * PAGE);
    CHECK(munmap(room, 16 * PAGE) == 0);
    for (int i = 0; i < ROUNDS; i++) {
        map = MAP(PAGE + 1, MAP_PRIVATE);
        CHECK(map != MAP_FAILED && all(map, 0, 2 * PAGE));
        memset(map, 2, 2 * PAGE);
        CHECK(munmap(map, PAGE + 1) == 0);
    }

    /* Unmapping the middle keeps the ends, and its place is given out again. */
    map = MAP(3 * PAGE, MAP_PRIVATE);
    CHECK(map != MAP_FAILED);
    memset(map, 3, 3 * PAGE);
    CHECK(munmap(map + PAGE, PAGE) == 0);
    char *middle = mmap(map + PAGE, PAGE, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    CHECK(middle == map + PAGE && all(middle, 0, PAGE) && all(map, 3, PAGE) && all(map + 2 * PAGE, 3, PAGE));
    /* A fixed mapping replaces what is there. */
    CHECK(mmap(map, PAGE, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED, -1, 0) == map && all(map, 0, PAGE));
    CHECK(syscall(SYS_mprotect, map, PAGE, PROT_READ | PROT_WRITE) == 0);
    CHECK(munmap(map, 3 * PAGE) == 0 && munmap(map, 3 * PAGE) == 0);
    FAILS(munmap(map + 1, PAGE), EINVAL);
    FAILS(munmap(map, 0), EINVAL);
    CHECK(MAP(0, MAP_PRIVATE) == MAP_FAILED);
    CHECK((errno = 0, MAP((size_t)3 << 30, MAP_PRIVATE) == MAP_FAILED) && errno == ENOMEM);

    /* More than the process has yet. */
    map = MAP(32u << 20, MAP_PRIVATE);
    CHECK(map != MAP_FAILED && all(map, 0, 32u << 20));
    memset(map, 4, 32u << 20);
    CHECK(munmap(map, 32u << 20) == 0);
    map = MAP(8u << 20, MAP_PRIVATE);
    CHECK(map != MAP_FAILED && all(map, 0, 8u << 20) && munmap(map, 8u << 20) == 0);

    /* The break, by the raw call: its number, or the old break if refused. */
    long old = syscall(SYS_brk, 0);
    CHECK(old > 0 && syscall(SYS_brk, old) == old && syscall(SYS_brk, 1) == old);

    /* Threads map at once and never share a page. */
    pthread_t threads[4];
    int marks[4];
    for (int i = 0; i < 4; i++) { marks[i] = i; CHECK(pthread_create(&threads[i], NULL, map_and_unmap, &marks[i]) == 0); }
    for (int i = 0; i < 4; i++) CHECK(pthread_join(threads[i], NULL) == 0);

    /* A child has its own copy, and shared memory stays shared. */
    char *shared = MAP(PAGE, MAP_SHARED);
    map = MAP(PAGE, MAP_PRIVATE);
    CHECK(shared != MAP_FAILED && map != MAP_FAILED);
    memset(map, 5, PAGE);
    pid_t pid = fork();
    CHECK(pid >= 0);
    if (pid == 0) {
        char *more = MAP(PAGE, MAP_PRIVATE);
        CHECK(more != MAP_FAILED && more != map && all(more, 0, PAGE) && all(map, 5, PAGE));
        memset(map, 6, PAGE);
        shared[0] = 7;
        CHECK(munmap(map, PAGE) == 0 && munmap(more, PAGE) == 0 && munmap(shared, PAGE) == 0);
        _exit(0);
    }
    int status;
    CHECK(waitpid(pid, &status, 0) == pid && status == 0);
    CHECK(shared[0] == 7 && all(map, 5, PAGE) && munmap(shared, PAGE) == 0 && munmap(map, PAGE) == 0);
}

/* ---- Latency. ---- */

static double now_us(void)
{
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec * 1e6 + t.tv_nsec / 1e3;
}

#define MEASURE(name, call)                                                 \
    do {                                                                    \
        double started = 0;                                                 \
        for (int i = -200; i < 2000; i++) {                                 \
            if (i == 0) started = now_us();                                 \
            call;                                                           \
        }                                                                   \
        printf("%s %.2f\n", name, (now_us() - started) / 2000);             \
    } while (0)

/* What a program asks of each descriptor: is it a terminal, and its flags. */
static void terminals(void)
{
    int fds[2], on = 1, off = 0;
    struct winsize size = { .ws_row = 7 }, set = { .ws_row = 31, .ws_col = 97 };
    struct termios settings;
    CHECK(pipe(fds) == 0);
    int file = open("/tmp/direct-terminals", O_RDWR | O_CREAT | O_TRUNC, 0600);
    int terminal = posix_openpt(O_RDWR | O_NOCTTY);
    CHECK(file >= 0 && terminal >= 0 && ioctl(terminal, TIOCSWINSZ, &set) == 0);
    for (int i = 0; i < ROUNDS; i++) {
        FAILS(isatty(fds[0]) - 1, ENOTTY);
        FAILS(isatty(file) - 1, ENOTTY);
        FAILS(isatty(9999) - 1, EBADF);
        FAILS(tcgetattr(fds[1], &settings), ENOTTY);
        CHECK(size.ws_row == 7);
        CHECK(isatty(terminal) == 1);
        CHECK(ioctl(fds[0], FIONBIO, &on) == 0 && fcntl(fds[0], F_GETFL) & O_NONBLOCK);
        CHECK(ioctl(fds[0], FIONBIO, &off) == 0 && !(fcntl(fds[0], F_GETFL) & O_NONBLOCK));
        CHECK(ioctl(fds[0], FIOCLEX) == 0 && fcntl(fds[0], F_GETFD) == FD_CLOEXEC);
        CHECK(ioctl(fds[0], FIONCLEX) == 0 && fcntl(fds[0], F_GETFD) == 0);
    }
    CHECK(ioctl(terminal, TIOCGWINSZ, &size) == 0 && size.ws_row == 31 && size.ws_col == 97);
    CHECK(tcgetattr(terminal, &settings) == 0 && settings.c_lflag & ECHO);
    settings.c_lflag &= ~(tcflag_t)ECHO;
    CHECK(tcsetattr(terminal, TCSANOW, &settings) == 0);
    memset(&settings, 0xff, sizeof(settings));
    CHECK(tcgetattr(terminal, &settings) == 0 && !(settings.c_lflag & ECHO));
    FAILS(ioctl(fds[0], FIOCLEX + 0x100), ENOTTY);
    CHECK(close(fds[0]) == 0 && close(fds[1]) == 0 && close(file) == 0 && close(terminal) == 0);
    CHECK(unlink("/tmp/direct-terminals") == 0);
}

static void bench(void)
{
    struct sigaction action = { .sa_handler = on_signal };
    struct statx x;
    struct stat st;
    int fds[2], dir = open("/tmp", O_RDONLY | O_DIRECTORY);
    MEASURE("sigaction", sigaction(SIGUSR1, &action, NULL));
    MEASURE("pipe_close_close", { CHECK(pipe(fds) == 0); close(fds[0]); close(fds[1]); });
    MEASURE("dup_close", close(dup(dir)));
    MEASURE("dup2", dup2(dir, 20));
    MEASURE("fstat_directory", fstat(dir, &st));
    MEASURE("statx", statx(AT_FDCWD, "/tmp", 0, STATX_BASIC_STATS, &x));
    MEASURE("getuid", getuid());
    MEASURE("mmap_munmap_64k", { char *map = MAP(PAGE, MAP_PRIVATE); munmap(map, PAGE); });
    MEASURE("mmap_munmap_1m", { char *map = MAP(16 * PAGE, MAP_PRIVATE); munmap(map, 16 * PAGE); });
    MEASURE("brk", syscall(SYS_brk, 0));
    MEASURE("isatty_directory", isatty(dir));
}

int main(int argc, char **argv)
{
    if (argc > 1 && strcmp(argv[1], "bench") == 0) { bench(); return 0; }
    duplicates();
    replaced_while_read();
    actions();
    identity();
    metadata();
    memory();
    terminals();
    printf("ok\n");
    return 0;
}
