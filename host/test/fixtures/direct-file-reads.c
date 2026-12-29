/*
 * Reads regular files of the root filesystem and checks every byte, and
 * lists directories there and on /tmp, for
 * host/test/direct-file-reads.test.ts and its browser counterpart
 * (docs/in-thread-kernel.md). The test builds /data/big: BIG_BYTES of
 * pattern(offset), and /data/many: MANY empty files, a directory and a
 * symbolic link. Exits with the line of the first wrong result.
 *
 *   check   contents, offsets, end of file, metadata, signals, changed files,
 *           directories
 *   lazy    a file the image names but does not hold; lazy-private and
 *           lazy-shared map it instead of reading it
 *   churn   reads by one thread while another writes enough to make a saved
 *           computer compact its journal several times
 *   warm    WARM_CALLS reads of cached pages and directories, for the
 *           per-syscall counters
 *   copy    WARM_CALLS copies of files into new directories
 *   bench   latency of repeated and of first reads
 */
#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define BIG_BYTES (5 * 1024 * 1024 + 123)
#define PAGE 65536
#define WARM_CALLS 200
#define MANY 300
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

/* ---- Directories. ---- */

/* Count each file-<n> of `dir` from its position on; returns how many other
 * names were seen, "." and ".." included. */
static int list(DIR *dir, int seen[MANY])
{
    struct dirent *entry;
    int others = 0, n;
    char end;
    for (errno = 0; (entry = readdir(dir)); errno = 0) {
        if (sscanf(entry->d_name, "file-%d%c", &n, &end) == 1 && n >= 0 && n < MANY) {
            CHECK(entry->d_type == DT_REG && entry->d_ino != 0);
            seen[n]++;
            continue;
        }
        others++;
        if (!strcmp(entry->d_name, "link")) CHECK(entry->d_type == DT_LNK);
        else CHECK(entry->d_type == DT_DIR);
    }
    CHECK(errno == 0);
    return others;
}

static void lists_all(DIR *dir, int others)
{
    int seen[MANY] = { 0 };
    CHECK(list(dir, seen) == others);
    for (int n = 0; n < MANY; n++) CHECK(seen[n] == 1);
    CHECK(readdir(dir) == NULL); /* the end stays the end */
}

/* `path` holds MANY files, a directory and a link. */
static void directory(const char *path)
{
    char name[300];
    int seen[MANY] = { 0 }, status;
    struct dirent *entry;
    DIR *dir = opendir(path);
    CHECK(dir);
    lists_all(dir, 4);
    rewinddir(dir);
    lists_all(dir, 4);

    /* Every position is one to return to. */
    long places[MANY + 4];
    char names[MANY + 4][32];
    rewinddir(dir);
    for (int i = 0; i < MANY + 4; i++) {
        places[i] = telldir(dir);
        CHECK((entry = readdir(dir)));
        snprintf(names[i], sizeof names[i], "%s", entry->d_name);
    }
    for (int i = MANY + 3; i >= 0; i -= 13) {
        seekdir(dir, places[i]);
        CHECK((entry = readdir(dir)) && !strcmp(entry->d_name, names[i]));
    }

    /* A change shows after a rewind; removing the files already listed
     * neither skips nor repeats another. */
    snprintf(name, sizeof name, "%s/late", path);
    CHECK(mkdir(name, 0755) == 0);
    rewinddir(dir);
    lists_all(dir, 5);
    CHECK(rmdir(name) == 0);
    rewinddir(dir);
    while ((entry = readdir(dir))) {
        int n;
        if (sscanf(entry->d_name, "file-%d", &n) != 1) continue;
        seen[n]++;
        snprintf(name, sizeof name, "%s/file-%d", path, n);
        CHECK(unlink(name) == 0);
    }
    for (int n = 0; n < MANY; n++) CHECK(seen[n] == 1);
    rewinddir(dir);
    memset(seen, 0, sizeof seen);
    CHECK(list(dir, seen) == 4);
    for (int n = 0; n < MANY; n++) CHECK(seen[n] == 0);

    /* Processes that share a description share its position. */
    int fd = dirfd(dir);
    char records[2048];
    CHECK(lseek(fd, 0, SEEK_SET) == 0);
    pid_t pid = fork();
    CHECK(pid >= 0);
    if (pid == 0) _exit(getdents(fd, (void *)records, sizeof records) > 0 && getdents(fd, (void *)records, sizeof records) == 0 ? 0 : 1);
    CHECK(waitpid(pid, &status, 0) == pid && WIFEXITED(status) && WEXITSTATUS(status) == 0);
    CHECK(getdents(fd, (void *)records, sizeof records) == 0);
    CHECK(lseek(fd, 0, SEEK_SET) == 0 && getdents(fd, (void *)records, sizeof records) > 0);
    CHECK(lseek(fd, -1, SEEK_SET) == -1 && errno == EINVAL);
    CHECK(read(fd, records, 1) == -1 && errno == EISDIR);
    CHECK(closedir(dir) == 0);

    /* A removed directory is empty, and its last close lets it go. */
    snprintf(name, sizeof name, "%s/gone", path);
    CHECK(mkdir(name, 0755) == 0 && (dir = opendir(name)) && rmdir(name) == 0);
    while ((entry = readdir(dir))) CHECK(entry->d_name[0] == '.');
    CHECK(closedir(dir) == 0 && access(name, F_OK) == -1 && errno == ENOENT);
    fd = open("/data/big", O_RDONLY);
    CHECK(fd >= 0 && getdents(fd, (void *)records, sizeof records) == -1 && errno == ENOTDIR && close(fd) == 0);
}

static void fill(const char *path)
{
    char name[300];
    CHECK(mkdir(path, 0755) == 0);
    for (int n = 0; n < MANY; n++) {
        snprintf(name, sizeof name, "%s/file-%d", path, n);
        CHECK(close(open(name, O_CREAT | O_EXCL | O_WRONLY, 0644)) == 0);
    }
    snprintf(name, sizeof name, "%s/sub", path);
    CHECK(mkdir(name, 0755) == 0);
    snprintf(name, sizeof name, "%s/link", path);
    CHECK(symlink("sub", name) == 0);
}

/* A new file of `length` bytes of pattern(0...). */
static int made(const char *path, size_t length)
{
    int fd = open(path, O_CREAT | O_EXCL | O_RDWR, 0644);
    CHECK(fd >= 0);
    for (size_t i = 0; i < length; i++) buffer[i] = pattern((off_t)i);
    CHECK(write(fd, buffer, length) == (ssize_t)length && lseek(fd, 0, SEEK_SET) == 0);
    return fd;
}

static void holds(int fd, size_t length)
{
    struct stat st;
    CHECK(fstat(fd, &st) == 0 && st.st_size == (off_t)length);
    memset(buffer, 0, sizeof buffer);
    CHECK(pread(fd, buffer, sizeof buffer, 0) == (ssize_t)length && matches(buffer, 0, length));
}

/* Files copied from where both descriptions stand, into new directories. */
static void copies(void)
{
    char dir[64], from[80], to[80];
    for (int i = 0; i < WARM_CALLS; i++) {
        size_t length = (size_t)(i * 977 % 30000), copied = 0;
        snprintf(dir, sizeof dir, "/data/copy-%d", i);
        snprintf(from, sizeof from, "%s/from", dir);
        snprintf(to, sizeof to, "%s/to", dir);
        CHECK(mkdir(dir, 0755) == 0 && mkdir(dir, 0755) == -1 && errno == EEXIST);
        int in = made(from, length), out = open(to, O_CREAT | O_EXCL | O_RDWR, 0644);
        ssize_t count;
        while ((count = copy_file_range(in, NULL, out, NULL, 1 << 20, 0)) > 0) copied += (size_t)count;
        CHECK(count == 0 && copied == length);
        CHECK(lseek(in, 0, SEEK_CUR) == (off_t)length && lseek(out, 0, SEEK_CUR) == (off_t)length);
        holds(out, length);
        CHECK(close(in) == 0 && close(out) == 0 && rmdir(dir) == -1 && errno == ENOTEMPTY);
        CHECK(unlink(from) == 0 && unlink(to) == 0 && rmdir(dir) == 0 && access(dir, F_OK) == -1);
    }
}

/* The kinds of copy that need more than two positions in kernel memory. */
static void other_copies(void)
{
    CHECK(mkdir("/data/copies", 0755) == 0);
    int in = made("/data/copies/from", 9000), out = open("/data/copies/to", O_CREAT | O_EXCL | O_RDWR, 0644);
    /* With offsets, the positions stay. */
    off_t in_at = 0, out_at = 0;
    CHECK(copy_file_range(in, &in_at, out, &out_at, 5000, 0) == 5000 && in_at == 5000 && out_at == 5000);
    CHECK(lseek(in, 0, SEEK_CUR) == 0 && lseek(out, 0, SEEK_CUR) == 0);
    CHECK(copy_file_range(in, &in_at, out, &out_at, 5000, 0) == 4000);
    holds(out, 9000);
    /* Over what is there, in part. */
    CHECK(lseek(in, 100, SEEK_SET) == 100 && lseek(out, 100, SEEK_SET) == 100);
    CHECK(copy_file_range(in, NULL, out, NULL, 50, 0) == 50 && lseek(out, 0, SEEK_CUR) == 150);
    holds(out, 9000);
    /* Within one description, and through a copy of the descriptor. */
    int same = dup(out);
    CHECK(same >= 0 && lseek(out, 9000, SEEK_SET) == 9000 && copy_file_range(out, NULL, same, NULL, 10, 0) == 0);
    int only_reads = open("/data/copies/from", O_RDONLY);
    CHECK(copy_file_range(in, NULL, only_reads, NULL, 10, 0) == -1 && errno == EBADF);
    CHECK(copy_file_range(in, NULL, 999, NULL, 10, 0) == -1 && errno == EBADF);
    CHECK(close(in) == 0 && close(out) == 0 && close(same) == 0 && close(only_reads) == 0);
    CHECK(unlink("/data/copies/from") == 0 && unlink("/data/copies/to") == 0 && rmdir("/data/copies") == 0);
}

static void check(void)
{
    copies();
    other_copies();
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

    directory("/data/many");
    fill("/data/made");
    directory("/data/made");
    fill("/tmp/made");
    directory("/tmp/made");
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
    for (int i = 0; i < WARM_CALLS; i++) {
        DIR *dir = opendir("/data");
        CHECK(dir);
        while (readdir(dir)) {}
        CHECK(closedir(dir) == 0);
    }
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

/* The first use of the file is a mapping of it, which has to wait for it. */
static void lazy_mapped(int flags)
{
    static const char line[] = "a file fetched on first use\n";
    int fd = open("/data/lazy", O_RDONLY);
    struct stat st;
    CHECK(fd >= 0 && fstat(fd, &st) == 0);
    unsigned char *at = mmap(NULL, st.st_size, PROT_READ, flags, fd, 0);
    CHECK(at != MAP_FAILED);
    for (off_t i = 0; i < st.st_size; i++)
        CHECK(at[i] == (unsigned char)line[i % (off_t)(sizeof line - 1)]);
    CHECK(munmap(at, st.st_size) == 0 && close(fd) == 0);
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
    double started = 0;
    for (int i = -20; i < 200; i++) {
        if (i == 0) started = now_us();
        DIR *dir = opendir("/data/many");
        int entries = 0;
        CHECK(dir);
        while (readdir(dir)) entries++;
        CHECK(entries == MANY + 4 && closedir(dir) == 0);
    }
    printf("list_%d_entries %.2f\n", MANY, (now_us() - started) / 200);
    started = now_us();
    for (int i = 0; i < 200; i++) CHECK(closedir(opendir("/data")) == 0);
    printf("open_close_directory %.2f\n", (now_us() - started) / 200);
}

int main(int argc, char **argv)
{
    const char *mode = argc > 1 ? argv[1] : "check";
    if (strcmp(mode, "warm") == 0) warm();
    else if (strcmp(mode, "lazy") == 0) lazy();
    else if (strcmp(mode, "lazy-private") == 0) lazy_mapped(MAP_PRIVATE);
    else if (strcmp(mode, "lazy-shared") == 0) lazy_mapped(MAP_SHARED);
    else if (strcmp(mode, "churn") == 0) churn();
    else if (strcmp(mode, "copy") == 0) copies();
    else if (strcmp(mode, "bench") == 0) bench();
    else check();
    printf("ok\n");
    return 0;
}
