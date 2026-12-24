/*
 * Reads regular files of the root filesystem and checks every byte, for
 * host/test/direct-file-reads.test.ts and its browser counterpart
 * (docs/in-thread-kernel.md). The test builds /data/big: BIG_BYTES of
 * pattern(offset). Exits with the line of the first wrong result.
 *
 *   check   contents, offsets, end of file, metadata, signals, changed files
 *   lazy    a file the image names but does not hold
 *   churn   reads by one thread while another writes enough to make a saved
 *           computer compact its journal several times
 *   warm    WARM_CALLS reads of cached pages, for the per-syscall counters
 *   bench   latency of repeated and of first reads
 */
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>

#define BIG_BYTES (5 * 1024 * 1024 + 123)
#define PAGE 65536
#define WARM_CALLS 200
#define CHECK(condition) do { if (!(condition)) { \
    fprintf(stderr, "line %d: %s (errno %d)\n", __LINE__, #condition, errno); exit(1); } } while (0)

static unsigned char buffer[3 * PAGE];

static unsigned char pattern(off_t offset)
{
    return (unsigned char)(offset / 253 + offset);
}

static int matches(const unsigned char *bytes, off_t offset, size_t length)
{
    for (size_t i = 0; i < length; i++)
        if (bytes[i] != pattern(offset + (off_t)i)) return 0;
    return 1;
}

static volatile sig_atomic_t signals;
static void on_signal(int number) { (void)number; signals++; }

static void check(void)
{
    int fd = open("/data/big", O_RDONLY);
    CHECK(fd >= 0);
    struct stat st, path;
    CHECK(fstat(fd, &st) == 0 && st.st_size == BIG_BYTES && S_ISREG(st.st_mode));
    CHECK(stat("/data/big", &path) == 0 && path.st_ino == st.st_ino && path.st_size == st.st_size);
    CHECK(stat("/data/missing", &path) == -1 && errno == ENOENT);
    CHECK(access("/data/big", F_OK) == 0 && access("/data/big", R_OK | W_OK) == 0);
    /* Root may run a file only if someone may. */
    CHECK(access("/data/big", X_OK) == -1 && errno == EACCES && access("/bin/probe", X_OK) == 0);
    CHECK(access("/data/missing", F_OK) == -1 && errno == ENOENT);
    CHECK(access("/data/big/below", F_OK) == -1 && errno == ENOTDIR);
    CHECK(access("/data/big", 8) == -1 && errno == EINVAL);
    int data = open("/data", O_RDONLY | O_DIRECTORY);
    CHECK(data >= 0 && faccessat(data, "big", R_OK, 0) == 0 && faccessat(data, "big", R_OK, AT_EACCESS) == 0);
    CHECK(faccessat(data, "missing", F_OK, 0) == -1 && errno == ENOENT);
    CHECK(close(data) == 0);

    /* Twice, so the second pass finds pages the first brought in. */
    for (int pass = 0; pass < 2; pass++) {
        /* Around cache pages, file blocks, and the block map's levels. */
        static const off_t edges[] = { 0, 4096, 10 * 4096, PAGE, 2 * PAGE, (10 + 1024) * 4096L, BIG_BYTES };
        for (size_t i = 0; i < sizeof edges / sizeof *edges; i++) {
            for (int delta = -9; delta <= 9; delta += 3) {
                off_t at = edges[i] + delta;
                if (at < 0) continue;
                for (size_t length = 1; length <= sizeof buffer; length = length * 7 + 5) {
                    size_t expected = at >= BIG_BYTES ? 0
                        : (off_t)length < BIG_BYTES - at ? length : (size_t)(BIG_BYTES - at);
                    memset(buffer, 0xee, sizeof buffer);
                    CHECK(pread(fd, buffer, length, at) == (ssize_t)expected);
                    CHECK(matches(buffer, at, expected));
                    /* Nothing past the returned bytes was touched. */
                    if (expected < sizeof buffer) CHECK(buffer[expected] == 0xee);
                }
            }
        }
        CHECK(lseek(fd, 0, SEEK_CUR) == (pass ? BIG_BYTES : 0));
        /* read(2) moves the offset by what it returned, to the end and no further. */
        CHECK(lseek(fd, 0, SEEK_SET) == 0);
        off_t at = 0;
        for (size_t length = 1;; length = (length * 5 + 3) % sizeof buffer + 1) {
            ssize_t count = read(fd, buffer, length);
            CHECK(count >= 0);
            if (count == 0) break;
            CHECK(matches(buffer, at, (size_t)count));
            at += count;
            CHECK(lseek(fd, 0, SEEK_CUR) == at);
        }
        CHECK(at == BIG_BYTES);
        CHECK(read(fd, buffer, 10) == 0);
    }
    CHECK(lseek(fd, -10, SEEK_END) == BIG_BYTES - 10);
    CHECK(read(fd, buffer, 100) == 10 && matches(buffer, BIG_BYTES - 10, 10));

    CHECK(pread(fd, buffer, 1, -1) == -1 && errno == EINVAL);
    CHECK(pread(fd, (void *)0xfffffff0u, 64, 0) == -1 && errno == EFAULT);
    CHECK(write(fd, "x", 1) == -1 && errno == EBADF);
    int unreadable = open("/data/big", O_WRONLY);
    CHECK(unreadable >= 0 && pread(unreadable, buffer, 1, 0) == -1 && errno == EBADF);
    CHECK(close(unreadable) == 0);

    /* A caught signal is delivered while the program does nothing but read,
     * and no read is cut short. */
    struct sigaction action = { .sa_handler = on_signal };
    CHECK(sigaction(SIGALRM, &action, NULL) == 0);
    struct sigevent event = { .sigev_notify = SIGEV_SIGNAL, .sigev_signo = SIGALRM };
    struct itimerspec every_5ms = { { 0, 5000000 }, { 0, 5000000 } };
    timer_t timer;
    CHECK(timer_create(CLOCK_MONOTONIC, &event, &timer) == 0);
    CHECK(timer_settime(timer, 0, &every_5ms, NULL) == 0);
    for (off_t offset = 0; signals < 5; offset = (offset + 12345) % (BIG_BYTES - 8192)) {
        CHECK(pread(fd, buffer, 8192, offset) == 8192);
        CHECK(matches(buffer, offset, 8192));
    }
    CHECK(timer_delete(timer) == 0);

    /* A changed file reads back its changes at once, through every
     * descriptor, over cached pages and past the old end. */
    int writer = open("/data/changed", O_RDWR);
    int reader = open("/data/changed", O_RDONLY);
    CHECK(writer >= 0 && reader >= 0);
    CHECK(pread(reader, buffer, 100, 0) == 100 && matches(buffer, 0, 100));
    CHECK(pwrite(writer, "CHANGED", 7, 40) == 7);
    CHECK(pread(reader, buffer, 100, 0) == 100);
    CHECK(memcmp(buffer + 40, "CHANGED", 7) == 0 && matches(buffer, 0, 40) && matches(buffer + 47, 47, 53));
    CHECK(fstat(reader, &st) == 0);
    off_t size = st.st_size;
    CHECK(pwrite(writer, "tail", 4, size + 5000) == 4);
    CHECK(fstat(reader, &st) == 0 && st.st_size == size + 5004);
    CHECK(pread(reader, buffer, sizeof buffer, size) == 5004);
    CHECK(buffer[0] == 0 && buffer[4999] == 0 && memcmp(buffer + 5000, "tail", 4) == 0);
    CHECK(ftruncate(writer, 10) == 0);
    CHECK(pread(reader, buffer, 100, 0) == 10 && matches(buffer, 0, 10));
    CHECK(pread(reader, buffer, 100, 10) == 0);

    /* An unlinked file stays readable until its last close, and a sync after
     * that close reports no error. */
    CHECK(unlink("/data/changed") == 0);
    CHECK(open("/data/changed", O_RDONLY) == -1 && errno == ENOENT);
    CHECK(pread(reader, buffer, 100, 0) == 10 && matches(buffer, 0, 10));
    CHECK(close(writer) == 0 && close(reader) == 0);
    int created = open("/data/created", O_CREAT | O_EXCL | O_RDWR, 0600);
    CHECK(created >= 0 && write(created, "new", 3) == 3 && lseek(created, 0, SEEK_SET) == 0);
    CHECK(read(created, buffer, 10) == 3 && memcmp(buffer, "new", 3) == 0);
    CHECK(fsync(created) == 0 && close(created) == 0);

    char link[64];
    CHECK(symlink("/data/big", "/data/link") == 0);
    ssize_t length = readlink("/data/link", link, sizeof link);
    CHECK(length == 9);
    int linked = open("/data/link", O_RDONLY);
    CHECK(linked >= 0 && read(linked, buffer, 50) == 50 && matches(buffer, 0, 50));
    CHECK(close(linked) == 0 && close(fd) == 0);
}

static void warm(void)
{
    int fd = open("/data/big", O_RDONLY);
    CHECK(fd >= 0 && pread(fd, buffer, 4096, 0) == 4096);
    for (int i = 0; i < WARM_CALLS; i++) {
        struct stat st;
        CHECK(pread(fd, buffer, 4096, i) == 4096 && matches(buffer, i, 4096));
        CHECK(lseek(fd, i, SEEK_SET) == i && read(fd, buffer, 100) == 100 && matches(buffer, i, 100));
        CHECK(fstat(fd, &st) == 0 && stat("/data/big", &st) == 0);
        CHECK(access("/data/big", R_OK) == 0 && access("/data/none", F_OK) == -1);
        int again = open("/data/big", O_RDONLY);
        CHECK(again >= 0 && close(again) == 0);
    }
    CHECK(close(fd) == 0);
}

static void lazy(void)
{
    static const char line[] = "a file fetched on first use\n";
    const size_t line_length = sizeof line - 1;
    int fd = open("/data/lazy", O_RDONLY);
    struct stat st;
    CHECK(fd >= 0 && fstat(fd, &st) == 0 && st.st_size == (off_t)(5000 * line_length));
    for (int pass = 0; pass < 2; pass++) {
        off_t at = 0;
        CHECK(lseek(fd, 0, SEEK_SET) == 0);
        for (ssize_t count; (count = read(fd, buffer, 1000)) != 0; at += count) {
            CHECK(count > 0);
            for (ssize_t i = 0; i < count; i++)
                CHECK(buffer[i] == (unsigned char)line[(at + i) % (off_t)line_length]);
        }
        CHECK(at == st.st_size);
        CHECK(pread(fd, buffer, 10, st.st_size) == 0);
    }
    CHECK(close(fd) == 0);
}

static volatile int writing = 1;

static void *read_while_writing(void *unused)
{
    static unsigned char bytes[20000];
    (void)unused;
    long reads = 0;
    int fd = open("/data/big", O_RDONLY);
    CHECK(fd >= 0);
    for (off_t offset = 0; writing || reads < 1000; offset = (offset + 77777) % (BIG_BYTES - 20000), reads++) {
        CHECK(pread(fd, bytes, sizeof bytes, offset) == (ssize_t)sizeof bytes);
        CHECK(matches(bytes, offset, sizeof bytes));
        if (reads % 16 == 0) {
            struct stat st;
            CHECK(stat("/data/big", &st) == 0 && st.st_size == BIG_BYTES);
            int again = open("/data/big", O_RDONLY);
            CHECK(again >= 0 && pread(again, bytes, 100, offset) == 100 && matches(bytes, offset, 100));
            CHECK(close(again) == 0);
        }
    }
    CHECK(close(fd) == 0);
    return NULL;
}

static void churn(void)
{
    pthread_t reader;
    CHECK(pthread_create(&reader, NULL, read_while_writing, NULL) == 0);
    int fd = open("/data/churn", O_CREAT | O_TRUNC | O_RDWR, 0600);
    CHECK(fd >= 0);
    enum { BLOCKS = 16, ROUNDS = 24 };
    for (int round = 1; round <= ROUNDS; round++) {
        /* Rewrite 1 MiB, then check all of it before the next round. */
        for (int block = 0; block < BLOCKS; block++) {
            memset(buffer, round * 7 + block, PAGE);
            for (size_t done = 0; done < PAGE;) {
                ssize_t count = pwrite(fd, buffer + done, PAGE - done, (off_t)block * PAGE + done);
                CHECK(count > 0);
                done += (size_t)count;
            }
        }
        for (int block = 0; block < BLOCKS; block++) {
            CHECK(pread(fd, buffer, PAGE, (off_t)block * PAGE) == PAGE);
            for (int i = 0; i < PAGE; i++) CHECK(buffer[i] == (unsigned char)(round * 7 + block));
        }
        CHECK(round % 8 != 0 || fsync(fd) == 0);
    }
    writing = 0;
    CHECK(pthread_join(reader, NULL) == 0);
    CHECK(fsync(fd) == 0 && close(fd) == 0);
}

static double now_us(void)
{
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return ts.tv_sec * 1e6 + ts.tv_nsec / 1e3;
}

static int by_value(const void *a, const void *b)
{
    double x = *(const double *)a, y = *(const double *)b;
    return (x > y) - (x < y);
}

/* The median of 21 rounds of `calls` calls, in microseconds per call. */
#define MEASURE(name, calls, call) do { \
    double rounds[21]; \
    for (int r = 0; r < 21; r++) { \
        double start = now_us(); \
        for (int i = 0; i < (calls); i++) { call; } \
        rounds[r] = (now_us() - start) / (calls); \
    } \
    qsort(rounds, 21, sizeof *rounds, by_value); \
    printf("%s %.2f\n", name, rounds[10]); \
} while (0)

static void bench(void)
{
    int fd = open("/data/big", O_RDONLY);
    CHECK(fd >= 0);
    /* First reads, one per cache page. */
    double start = now_us();
    int pages = BIG_BYTES / PAGE;
    for (int i = 0; i < pages; i++) CHECK(pread(fd, buffer, 4096, (off_t)i * PAGE) == 4096);
    printf("first_pread_4k %.2f\n", (now_us() - start) / pages);
    MEASURE("pread_1", 200, CHECK(pread(fd, buffer, 1, i) == 1));
    MEASURE("pread_4k", 200, CHECK(pread(fd, buffer, 4096, 0) == 4096));
    MEASURE("pread_64k", 100, CHECK(pread(fd, buffer, PAGE, 0) == PAGE));
    MEASURE("read_8k", 200, { if (i % 8 == 0) lseek(fd, 0, SEEK_SET); CHECK(read(fd, buffer, 8192) == 8192); });
    MEASURE("pread_eof", 200, CHECK(pread(fd, buffer, 4096, BIG_BYTES) == 0));
    struct stat st;
    MEASURE("fstat", 200, CHECK(fstat(fd, &st) == 0));
    MEASURE("open_close", 100, { int again = open("/data/big", O_RDONLY); CHECK(again >= 0); close(again); });
    CHECK(close(fd) == 0);
}

int main(int argc, char **argv)
{
    const char *mode = argc > 1 ? argv[1] : "check";
    if (strcmp(mode, "warm") == 0) warm();
    else if (strcmp(mode, "lazy") == 0) lazy();
    else if (strcmp(mode, "churn") == 0) churn();
    else if (strcmp(mode, "bench") == 0) bench();
    else check();
    printf("ok\n");
    return 0;
}
