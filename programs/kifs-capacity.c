#include <errno.h>
#include <fcntl.h>
#include <inttypes.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/statfs.h>
#include <time.h>
#include <unistd.h>

/* Exercise a disposable volume supplied by the harness through guest syscalls.
 * The caller chooses the parent. O_EXCL prevents collisions with existing data. */
static void require(int ok, const char *operation)
{
    if (!ok) {
        fprintf(stderr, "%s failed (errno %d)\n", operation, errno);
        exit(1);
    }
}

static struct statfs usage(void)
{
    struct statfs result;
    require(statfs(".", &result) == 0, "statfs");
    return result;
}

static void name(char *buffer, unsigned number)
{
    snprintf(buffer, 32, "entry-%08u", number);
}

static int create(const char *path)
{
    return open(path, O_CREAT | O_WRONLY | O_EXCL, 0600);
}

static void require_absent(const char *path)
{
    struct stat st;
    require(lstat(path, &st) == -1 && errno == ENOENT, "failed create left a name");
}

static void fill_small_volume(void)
{
    struct statfs initial = usage();
    require(initial.f_blocks <= 1024, "expected small test volume");
    char block[4096];
    memset(block, 'x', sizeof(block));
    int fd = create("data");
    require(fd >= 0, "create data file");
    size_t blocks = 0;
    ssize_t written;
    while ((written = write(fd, block, sizeof(block))) == sizeof(block)) {
        require(++blocks <= initial.f_blocks, "data exceeds logical budget");
    }
    require(blocks > 0 && written == -1 && errno == ENOSPC, "data exhaustion");
    struct stat st;
    require(fstat(fd, &st) == 0 && st.st_size == (off_t)(blocks * sizeof(block)), "failed write changed size");
    require(close(fd) == 0, "close data");
    // Use any slack in the final logical metadata block.
    unsigned entries = 0;
    char path[32];
    for (;;) {
        name(path, entries);
        int entry = create(path);
        if (entry < 0) break;
        require(close(entry) == 0 && ++entries <= 4096, "unbounded metadata");
    }
    require(errno == ENOSPC, "metadata exhaustion");
    require_absent(path);
    struct statfs full = usage();
    require(full.f_bavail == 0, "full volume still reports available blocks");
    require(unlink("data") == 0, "release data and metadata");
    require(usage().f_bfree >= full.f_bfree + blocks, "reclaim data blocks");
    fd = create(path);
    require(fd >= 0 && write(fd, block, sizeof(block)) == sizeof(block) && close(fd) == 0, "reuse failed name");
    for (unsigned i = 0; i <= entries; i++) {
        name(path, i);
        require(unlink(path) == 0, "reclaim names");
    }
    require(usage().f_bfree == initial.f_bfree, "restore logical free space");
    printf("capacity exhaustion passed blocks=%zu residual_entries=%u\n", blocks, entries);
}

static void many_files(unsigned count)
{
    struct statfs before = usage();
    char path[32];
    // Descending names exercise repeated insertions at the start of a leaf.
    for (unsigned remaining = count; remaining > 0; --remaining) {
        unsigned i = remaining - 1;
        name(path, i);
        int fd = create(path);
        unsigned char value = (unsigned char)i;
        require(fd >= 0 && write(fd, &value, 1) == 1 && close(fd) == 0, path);
    }
    struct statfs after = usage();
    require(after.f_bavail > 0 && before.f_bfree - after.f_bfree >= count, "live file accounting");
    struct stat st;
    name(path, count - 1);
    require(lstat(path, &st) == 0 && st.st_size == 1, "last entry");
    printf("capacity entries=%u inode=%" PRIuMAX " blocks=%" PRIuMAX " free=%" PRIuMAX " block_bytes=%lu\n",
           count, (uintmax_t)st.st_ino, (uintmax_t)after.f_blocks, (uintmax_t)after.f_bfree, (unsigned long)after.f_bsize);
}

static void saved_computer(int seed)
{
    if (seed) {
        require(mkdir("saved-dir", 0750) == 0, "create saved directory");
        int fd = create("saved-dir/state");
        require(fd >= 0 && pwrite(fd, "journal", 7, 8192) == 7, "create sparse journal file");
        require(fchown(fd, 41, 52) == 0 && fchmod(fd, 0640) == 0, "set saved owner and mode");
        require(fsync(fd) == 0 && close(fd) == 0, "sync saved data");
        require(link("saved-dir/state", "saved-link") == 0 && symlink("saved-link", "saved-sym") == 0, "link saved file");
    }
    struct stat dir, file, link, sym;
    require(lstat("saved-dir", &dir) == 0 && lstat("saved-dir/state", &file) == 0 &&
            lstat("saved-link", &link) == 0 && lstat("saved-sym", &sym) == 0, "stat saved objects");
    require(file.st_ino == link.st_ino && file.st_nlink == 2 && S_ISLNK(sym.st_mode) &&
            file.st_uid == 41 && file.st_gid == 52 && (file.st_mode & 07777) == 0640, "saved identities");
    char contents[7];
    int fd = open("saved-sym", O_RDONLY);
    require(fd >= 0 && pread(fd, contents, sizeof(contents), 0) == 7 &&
            !memcmp(contents, (char[7]){0}, 7), "saved hole");
    require(pread(fd, contents, sizeof(contents), 8192) == 7 && !memcmp(contents, "journal", 7) &&
            close(fd) == 0, "saved file bytes");
    printf("saved objects %" PRIuMAX " %" PRIuMAX " %" PRIuMAX " size %" PRIuMAX " mtime %" PRIdMAX ".%ld\n",
           (uintmax_t)dir.st_ino, (uintmax_t)file.st_ino, (uintmax_t)sym.st_ino, (uintmax_t)file.st_size,
           (intmax_t)file.st_mtim.tv_sec, file.st_mtim.tv_nsec);
    struct statfs fs = usage();
    printf("geometry %" PRIuMAX " %" PRIuMAX "\n", (uintmax_t)fs.f_blocks, (uintmax_t)fs.f_files);
}

static uint64_t monotonic_ns(void)
{
    struct timespec ts;
    require(clock_gettime(CLOCK_MONOTONIC, &ts) == 0, "clock");
    return (uint64_t)ts.tv_sec * 1000000000 + ts.tv_nsec;
}

enum { stat_file_count = 512, stat_calls = 512 };

static void seed_stat(void)
{
    require(mkdir("stat-workload", 0700) == 0 && chdir("stat-workload") == 0, "create stat directory");
    for (unsigned i = 0; i < stat_file_count; ++i) {
        char path[32];
        name(path, i);
        int fd = create(path);
        require(fd >= 0 && write(fd, "x", 1) == 1 && close(fd) == 0, "create stat file");
    }
}

/* Rotate the three syscall loops to avoid always timing one immediately
 * after opening the descriptors. The host alternates saved computers. */
static void warm_stat(unsigned width, uint32_t seed, unsigned first)
{
    require(chdir("stat-workload") == 0, "open saved stat directory");
    static char paths[stat_file_count][32];
    uint16_t requested[stat_calls];
    for (unsigned i = 0; i < width; ++i) name(paths[i], i);
    for (unsigned i = 0; i < stat_calls; ++i) {
        seed = seed * 1664525u + 1013904223u;
        requested[i] = (seed >> 16) % width;
    }
    int fd = open(paths[0], O_RDONLY);
    struct stat st;
    require(fd >= 0 && fstat(fd, &st) == 0 && st.st_size == 1, "open stat control descriptor");
    ino_t inode = st.st_ino;
    uint64_t checksum = 0;
    uint64_t elapsed[3];
    for (unsigned shift = 0; shift < 3; ++shift) {
        unsigned operation = (first + shift) % 3;
        uint64_t start = monotonic_ns();
        for (unsigned i = 0; i < stat_calls; ++i) {
            if (operation == 0) {
                require(stat(paths[requested[i]], &st) == 0 && st.st_size == 1 &&
                        S_ISREG(st.st_mode) && (st.st_mode & 0777) == 0600, "random pathname stat");
                checksum = checksum * 1099511628211u + (uint64_t)st.st_ino;
            } else if (operation == 1) {
                require(fstat(fd, &st) == 0 && st.st_ino == inode, "descriptor stat");
            } else {
                require(getppid() >= 0, "get parent pid");
            }
        }
        elapsed[operation] = monotonic_ns() - start;
    }
    require(close(fd) == 0, "close stat control descriptor");
    printf("warm-stat %" PRIu64 " %" PRIu64 " %" PRIu64 " %" PRIu64 "\n",
           checksum, elapsed[0], elapsed[1], elapsed[2]);
}

/* Measure the common syscall path separately from pathname and data I/O. */
static void profile_path(void)
{
    enum { calls = 2048 };
    char path[32];
    name(path, 0);
    int fd = create(path);
    struct stat st;
    require(fd >= 0 && fstat(fd, &st) == 0, "create control file");
    ino_t ino = st.st_ino;
    uint64_t start = monotonic_ns();
    for (unsigned i = 0; i < calls; ++i)
        require(getppid() >= 0, "get parent pid");
    uint64_t pid_done = monotonic_ns();
    for (unsigned i = 0; i < calls; ++i)
        require(fstat(fd, &st) == 0 && st.st_ino == ino, "stat control descriptor");
    uint64_t fd_done = monotonic_ns();
    for (unsigned i = 0; i < calls; ++i) {
        name(path, 0);
        require(stat(path, &st) == 0 && st.st_ino == ino, "stat control name");
    }
    uint64_t path_done = monotonic_ns();
    require(close(fd) == 0 && unlink(path) == 0, "release control file");
    printf("path-control-ns %" PRIu64 " %" PRIu64 " %" PRIu64 "\n",
           pid_done - start, fd_done - pid_done, path_done - fd_done);
}

/* The harness snapshots positioned host I/O around each guest invocation.
 * Directory entries from one phase are the input to the next. */
static void profile_io(const char *mode)
{
    int empty = !strcmp(mode, "profile-empty"), modify = !strcmp(mode, "profile-write");
    int remove_files = !strcmp(mode, "profile-unlink");
    char path[32];
    uint64_t start = monotonic_ns();
    if (empty || modify || remove_files) {
        for (unsigned i = 0; i < 512; ++i) {
            name(path, i);
            if (remove_files) {
                require(unlink(path) == 0, "profile unlink");
            } else {
                int fd = empty ? create(path) : open(path, O_WRONLY);
                unsigned char value = (unsigned char)i;
                require(fd >= 0 && (empty || write(fd, &value, 1) == 1) && close(fd) == 0, "profile file");
            }
        }
    } else if (!strcmp(mode, "profile-stat")) {
        uint32_t random = 314159;
        for (unsigned i = 0; i < 2048; ++i) {
            random = random * 1664525u + 1013904223u;
            name(path, (random >> 16) % 512);
            struct stat st;
            require(stat(path, &st) == 0 && st.st_size == 1, "profile random stat");
        }
    } else if (!strcmp(mode, "profile-read")) {
        static unsigned char expected[65536], actual[sizeof(expected)];
        int fd = open("profile-stream-data", O_RDONLY);
        require(fd >= 0, "profile open stream for reading");
        for (unsigned i = 0; i < 32; ++i) {
            expected[0] = i;
            require(read(fd, actual, sizeof(actual)) == sizeof(actual) &&
                    memcmp(actual, expected, sizeof(actual)) == 0, "profile verify stream");
        }
        require(close(fd) == 0, "profile close read stream");
    } else if (!strcmp(mode, "profile-stream-single")) {
        // 2026-11-30: Submit the same 2 MiB stream in one guest call to
        // exercise the journal's atomic admission across frame boundaries.
        const size_t width = 65536, count = 32;
        unsigned char *bytes = calloc(count, width);
        require(bytes != NULL, "allocate profile stream");
        for (size_t i = 0; i < count; ++i)
            bytes[i * width] = i;
        start = monotonic_ns();
        int fd = create("profile-stream-data");
        require(fd >= 0 && write(fd, bytes, count * width) == (ssize_t)(count * width) &&
                close(fd) == 0, "profile single stream write");
        printf("profile-ns %" PRIu64 "\n", monotonic_ns() - start);
        free(bytes);
        return;
    } else if (!strcmp(mode, "profile-stream")) {
        static unsigned char block[65536];
        int fd = create("profile-stream-data");
        require(fd >= 0, "profile create stream");
        for (unsigned i = 0; i < 32; ++i) {
            block[0] = i;
            require(write(fd, block, sizeof(block)) == sizeof(block), "profile stream write");
        }
        require(close(fd) == 0, "profile close stream");
    } else {
        require(!strcmp(mode, "profile-sync"), "unknown profile operation");
        int fd = open("profile-stream-data", O_RDWR);
        require(fd >= 0, "profile open sync target");
        start = monotonic_ns();
        require(fsync(fd) == 0, "profile fsync");
        printf("profile-ns %" PRIu64 "\n", monotonic_ns() - start);
        require(close(fd) == 0, "profile close synced file");
        return;
    }
    printf("profile-ns %" PRIu64 "\n", monotonic_ns() - start);
}

static void expect_watch_event(int watcher, unsigned kind, const char *name)
{
    if (watcher < 0) return;
    unsigned char event[256];
    size_t length = strlen(name);
    require(read(watcher, event, sizeof(event)) == (ssize_t)(length + 1) &&
        event[0] == kind && !memcmp(&event[1], name, length), "read directory watch event");
}

enum { repeat_entries = 512, repeat_writes = 513, repeat_bytes = 17, repeat_seed = 4096 };

static void repeat_io(const char *action, const char *mode)
{
    enum { overwrite_mode, append_mode, burst_mode, spread_mode, write_modes };
    static const char *const names[write_modes] = { "overwrite", "append", "burst", "spread" };
    size_t length = strcspn(mode, "-");
    const int watched = !strcmp(mode + length, "-watched");
    require(mode[length] == '\0' || watched, "repeated write watch mode");
    unsigned selected = overwrite_mode;
    while (selected < write_modes
            && (strlen(names[selected]) != length || memcmp(names[selected], mode, length)))
        ++selected;
    require(selected < write_modes, "repeated write mode");
    const int spread = selected == spread_mode;
    const int append = selected == append_mode;
    const int burst = selected == burst_mode;
    char path[32];
    if (!strcmp(action, "repeat-seed")) {
        require(mkdir("repeat-io", 0700) == 0 && chdir("repeat-io") == 0, "seed repeated write directory");
        for (unsigned i = 0; i < (spread ? repeat_entries : 1); ++i) {
            name(path, i);
            int fd = create(path);
            require(fd >= 0, "seed repeated write file");
            if (!spread && !append) {
                char initial[repeat_seed];
                memset(initial, 's', sizeof(initial));
                require(write(fd, initial, sizeof(initial)) == sizeof(initial), "seed overwrite block");
            }
            require(close(fd) == 0, "close repeated write seed");
        }
        int dir = open(".", O_DIRECTORY | O_RDONLY);
        require(dir >= 0 && fsync(dir) == 0 && close(dir) == 0, "sync repeated write seed");
        return;
    }
    require(chdir("repeat-io") == 0, "enter repeated write directory");
    if (!strcmp(action, "repeat-verify")) {
        for (unsigned i = 0; i < (spread ? repeat_entries : 1); ++i) {
            name(path, i);
            int fd = open(path, O_RDONLY);
            require(fd >= 0, "open repeated write result");
            char bytes[repeat_writes * repeat_bytes];
            size_t expected = spread ? 1 : append ? sizeof(bytes) : repeat_seed;
            require(read(fd, bytes, sizeof(bytes)) == (ssize_t)expected, "verify repeated write size");
            for (size_t j = 0; j < expected; ++j) {
                char value = spread ? 'b' : append ? (char)(j / repeat_bytes) :
                    j >= 23 && j < 23 + repeat_bytes ? (char)(repeat_writes - 1) : 's';
                require(bytes[j] == value, "verify repeated write contents");
            }
            require(close(fd) == 0 && unlink(path) == 0, "remove repeated write result");
        }
        require(chdir("..") == 0 && rmdir("repeat-io") == 0, "remove repeated write directory");
        return;
    }
    require(!strcmp(action, "repeat-io"), "repeated write action");
    int watcher = -1;
    if (watched) {
        int dir = open(".", O_DIRECTORY | O_RDONLY);
        watcher = open("/dev/kandelo/fs-events", O_RDWR | O_NONBLOCK);
        require(dir >= 0 && watcher >= 0, "open repeated write watch");
        unsigned char selector[] = { dir, dir >> 8, dir >> 16, dir >> 24 };
        require(write(watcher, selector, sizeof(selector)) == sizeof(selector) && close(dir) == 0,
                "bind repeated write watch");
    }
    name(path, 0);
    int fd = spread ? -1 : open(path, O_RDWR | (append ? O_APPEND : 0));
    require(spread || fd >= 0, "open repeated write target");
    uint64_t sync_ns = 0;
    uint64_t start = monotonic_ns();
    for (unsigned i = 0; i < repeat_writes; ++i) {
        if (spread) {
            name(path, i ? i - 1 : 0);
            int target = open(path, O_RDWR);
            require(target >= 0 && write(target, i ? "b" : "a", 1) == 1 && close(target) == 0,
                    "write existing entry");
            expect_watch_event(watcher, 2, path);
            continue;
        }
        char bytes[repeat_bytes];
        memset(bytes, i, sizeof(bytes));
        ssize_t count = append ? write(fd, bytes, sizeof(bytes)) : pwrite(fd, bytes, sizeof(bytes), 23);
        require(count == sizeof(bytes), "repeated write");
        expect_watch_event(watcher, 2, path);
        if (burst && ((i + 1) % 64 == 0 || i + 1 == repeat_writes)) {
            uint64_t syncing = monotonic_ns();
            require(fsync(fd) == 0, "sync write burst");
            sync_ns += monotonic_ns() - syncing;
        }
    }
    uint64_t elapsed = monotonic_ns() - start;
    require(fd < 0 || close(fd) == 0, "close repeated write file");
    if (watcher >= 0) {
        char empty[256];
        require(read(watcher, empty, sizeof(empty)) < 0 && errno == EAGAIN && close(watcher) == 0,
                "drain repeated write watch");
    }
    printf("repeated-write-ns %" PRIu64 " %" PRIu64 "\n", elapsed, sync_ns);
}

static void watch_io(int watched)
{
    char path[32];
    enum { entries = 512, edits = 128 };
    for (unsigned i = 0; i < entries; ++i) {
        name(path, i);
        int fd = create(path);
        require(fd >= 0 && close(fd) == 0, "seed watched directory");
    }
    int watcher = -1;
    if (watched) {
        int directory = open(".", O_DIRECTORY | O_RDONLY);
        watcher = open("/dev/kandelo/fs-events", O_RDWR | O_NONBLOCK);
        require(directory >= 0 && watcher >= 0, "open directory watch");
        unsigned char selector[] = { directory, directory >> 8, directory >> 16, directory >> 24 };
        require(write(watcher, selector, sizeof(selector)) == sizeof(selector) && close(directory) == 0,
            "bind directory watch");
    }
    uint64_t start = monotonic_ns();
    int first = open("entry-00000000", O_RDWR);
    require(first >= 0 && write(first, "a", 1) == 1 && close(first) == 0, "first watched write");
    expect_watch_event(watcher, 2, "entry-00000000");
    uint64_t cold = monotonic_ns();
    for (unsigned i = 0; i < entries; ++i) {
        name(path, i);
        int fd = open(path, O_RDWR);
        require(fd >= 0 && write(fd, "b", 1) == 1 && close(fd) == 0, "write existing entry");
        expect_watch_event(watcher, 2, path);
    }
    uint64_t written = monotonic_ns();
    for (unsigned i = 0; i < edits; ++i) {
        int fd = create("new");
        require(fd >= 0, "create watched entry");
        expect_watch_event(watcher, 1, "new");
        require(write(fd, "c", 1) == 1, "write new entry");
        expect_watch_event(watcher, 2, "new");
        require(rename("new", "renamed") == 0, "rename watched entry");
        expect_watch_event(watcher, 1, "new");
        expect_watch_event(watcher, 1, "renamed");
        require(unlink("renamed") == 0 && close(fd) == 0, "delete watched entry");
        expect_watch_event(watcher, 1, "renamed");
    }
    uint64_t changed = monotonic_ns();
    if (watcher >= 0) {
        unsigned char empty[256];
        require(read(watcher, empty, sizeof(empty)) < 0 && errno == EAGAIN && close(watcher) == 0,
            "drain directory watch");
    }
    for (unsigned i = 0; i < entries; ++i) {
        name(path, i);
        require(unlink(path) == 0, "remove watch fixture");
    }
    printf("guest-watch-ns %" PRIu64 " %" PRIu64 " %" PRIu64 "\n", cold - start, written - cold, changed - written);
}

static void compare_io(void)
{
    enum { files = 512, lookups = 2048, chunks = 32 };
    static unsigned char data[65536], received[sizeof(data)];
    char path[32];
    uint64_t start = monotonic_ns();
    for (unsigned i = 0; i < files; ++i) {
        name(path, i);
        int fd = create(path);
        unsigned char value = i;
        require(fd >= 0 && write(fd, &value, 1) == 1 && close(fd) == 0, "create small file");
    }
    uint64_t created = monotonic_ns();
    uint32_t random = 314159;
    for (unsigned i = 0; i < lookups; ++i) {
        random = random * 1664525u + 1013904223u;
        unsigned index = (random >> 16) % files;
        name(path, index);
        struct stat st;
        require(stat(path, &st) == 0 && st.st_size == 1, "random stat");
    }
    uint64_t found = monotonic_ns();
    for (unsigned i = 0; i < sizeof(data); ++i) data[i] = i % 251;
    int fd = open("stream", O_CREAT | O_EXCL | O_RDWR, 0600);
    require(fd >= 0, "create stream");
    uint64_t opened = monotonic_ns();
    for (unsigned i = 0; i < chunks; ++i) {
        data[0] = i;
        require(write(fd, data, sizeof(data)) == sizeof(data), "sequential write");
    }
    uint64_t writes_done = monotonic_ns();
    require(fsync(fd) == 0, "sync stream");
    uint64_t written = monotonic_ns();
    require(lseek(fd, 0, SEEK_SET) == 0, "rewind");
    for (unsigned i = 0; i < chunks; ++i) {
        data[0] = i;
        require(read(fd, received, sizeof(received)) == sizeof(received)
                && memcmp(received, data, sizeof(data)) == 0, "sequential read");
    }
    require(close(fd) == 0, "close stream");
    uint64_t read_done = monotonic_ns();
    require(unlink("stream") == 0, "release stream");
    uint64_t stream_removed = monotonic_ns();
    for (unsigned i = 0; i < files; ++i) {
        name(path, i);
        require(unlink(path) == 0, "release small file");
    }
    uint64_t removed = monotonic_ns();
    printf("guest-detail-ns %" PRIu64 " %" PRIu64 " %" PRIu64 " %" PRIu64 "\n",
        writes_done - opened, written - writes_done, stream_removed - read_done, removed - stream_removed);
    printf("guest-io-ns %" PRIu64 " %" PRIu64 " %" PRIu64 " %" PRIu64 " %" PRIu64 "\n",
        created - start, found - created, written - found, read_done - written, removed - read_done);
}

static void sustain_journal(int write_rounds)
{
    enum { rounds = 46, width = 224 * 1024 };
    static unsigned char data[width];
    int fd = open("sustained-journal-data", write_rounds ? O_CREAT | O_EXCL | O_RDWR : O_RDONLY, 0640);
    require(fd >= 0, "open journal rollover file");
    if (write_rounds) {
        require(link("sustained-journal-data", "sustained-journal-link") == 0, "link journal rollover file");
        for (unsigned round = 0; round < rounds; ++round) {
            memset(data, round, sizeof(data));
            size_t offset = 0;
            while (offset < sizeof(data)) {
                ssize_t count = pwrite(fd, data + offset, sizeof(data) - offset, (off_t)offset);
                require(count > 0, "write across journal rollover");
                offset += (size_t)count;
            }
            require(fsync(fd) == 0, "sync across journal rollover");
        }
    }
    struct stat inode, alias;
    require(fstat(fd, &inode) == 0 && stat("sustained-journal-link", &alias) == 0 &&
            inode.st_ino == alias.st_ino && inode.st_nlink == 2 && inode.st_size == width,
            "verify journal rollover identity and link");
    size_t offset = 0;
    while (offset < sizeof(data)) {
        ssize_t count = read(fd, data + offset, sizeof(data) - offset);
        require(count > 0, "read journal rollover data");
        offset += (size_t)count;
    }
    for (size_t i = 0; i < sizeof(data); ++i) require(data[i] == rounds - 1, "verify journal rollover bytes");
    require(close(fd) == 0, "close journal rollover file");
    printf("journal rollover inode=%" PRIu64 " links=2 bytes=%u\n", (uint64_t)inode.st_ino, width);
}

/* A linker's output buffer on a journaled volume: an ordinary write fills
 * most of the redo log, then a MAP_SHARED output larger than the remaining
 * log is written, unmapped and renamed into place. The unmap's writeback
 * cannot fit until the log is checkpointed, and must neither fail munmap
 * nor block that checkpoint. `exec` then fences the mapped files again. */
enum { mapped_fill = 3000000, mapped_len = 2177278 };

static void write_all(int fd, const unsigned char *data, size_t len, const char *operation)
{
    size_t offset = 0;
    while (offset < len) {
        ssize_t count = write(fd, data + offset, len - offset);
        require(count > 0, operation);
        offset += (size_t)count;
    }
}

static void verify_mapped_output(void)
{
    int fd = open("mapped-output", O_RDONLY);
    require(fd >= 0, "open renamed mapped output");
    struct stat st;
    require(fstat(fd, &st) == 0 && st.st_size == mapped_len, "verify mapped output size");
    unsigned char first = 0, last = 0;
    require(pread(fd, &first, 1, 0) == 1 && pread(fd, &last, 1, mapped_len - 1) == 1,
            "read mapped output");
    require(first == 'M' && last == 'M', "verify mapped output bytes");
    require(close(fd) == 0, "close mapped output");
}

static void mapped_journal(char *self)
{
    static unsigned char fill[mapped_fill];
    memset(fill, 'F', sizeof(fill));
    int fd = open("mapped-fill", O_CREAT | O_EXCL | O_WRONLY, 0600);
    require(fd >= 0, "create journal fill");
    write_all(fd, fill, sizeof(fill), "write journal fill");
    require(close(fd) == 0, "close journal fill");

    fd = open("mapped-output.tmp", O_CREAT | O_EXCL | O_RDWR, 0600);
    require(fd >= 0, "create mapped output");
    require(ftruncate(fd, mapped_len) == 0, "size mapped output");
    unsigned char *map = mmap(NULL, mapped_len, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    require(map != MAP_FAILED, "map output");
    memset(map, 'M', mapped_len);
    require(munmap(map, mapped_len) == 0, "unmap output");
    require(close(fd) == 0, "close mapped output");
    require(rename("mapped-output.tmp", "mapped-output") == 0, "rename mapped output");
    verify_mapped_output();
    char *argv[] = { self, "verify-mapped-journal", ".", NULL };
    execv(self, argv);
    require(0, "exec after mapped output");
}

int main(int argc, char **argv)
{
    require(argc >= 3 && chdir(argv[2]) == 0, "open workload parent");
    if (argc == 3 && (!strcmp(argv[1], "seed-saved") || !strcmp(argv[1], "check-saved"))) {
        saved_computer(!strcmp(argv[1], "seed-saved"));
        return 0;
    }
    if (argc == 3 && !strcmp(argv[1], "seed-stat")) {
        seed_stat();
        return 0;
    }
    if (argc == 3 && !strcmp(argv[1], "mapped-journal")) {
        mapped_journal(argv[0]);
    }
    if (argc == 3 && !strcmp(argv[1], "verify-mapped-journal")) {
        verify_mapped_output();
        printf("mapped journal output verified\n");
        return 0;
    }
    if (argc == 3 && (!strcmp(argv[1], "sustain-journal") || !strcmp(argv[1], "verify-journal"))) {
        sustain_journal(!strcmp(argv[1], "sustain-journal"));
        return 0;
    }
    if (argc == 6 && !strcmp(argv[1], "warm-stat")) {
        unsigned long width = strtoul(argv[3], NULL, 10);
        unsigned long seed = strtoul(argv[4], NULL, 10);
        unsigned long first = strtoul(argv[5], NULL, 10);
        require(width > 0 && width <= stat_file_count && seed <= UINT32_MAX && first < 3, "stat parameters");
        warm_stat((unsigned)width, (uint32_t)seed, (unsigned)first);
        return 0;
    }
    if (argc == 3 && !strcmp(argv[1], "profile-path")) {
        require(mkdir("capacity-test", 0700) == 0 && chdir("capacity-test") == 0, "create control directory");
        profile_path();
        require(chdir("..") == 0 && rmdir("capacity-test") == 0, "release control directory");
        return 0;
    }
    if (argc == 3 && !strncmp(argv[1], "profile-", 8)) {
        if (!strcmp(argv[1], "profile-empty")) require(mkdir("capacity-test", 0700) == 0, "create profile directory");
        require(chdir("capacity-test") == 0, "enter profile directory");
        profile_io(argv[1]);
        if (!strcmp(argv[1], "profile-unlink")) {
            require(unlink("profile-stream-data") == 0 && chdir("..") == 0 && rmdir("capacity-test") == 0, "clean profile");
        }
        return 0;
    }
    if (argc == 4 && !strncmp(argv[1], "repeat-", 7)) {
        repeat_io(argv[1], argv[3]);
        return 0;
    }
    require(mkdir("capacity-test", 0700) == 0 && chdir("capacity-test") == 0, "create workload directory");
    if (argc == 3 && (!strcmp(argv[1], "compare-watched") || !strcmp(argv[1], "compare-unwatched"))) {
        watch_io(!strcmp(argv[1], "compare-watched"));
        require(chdir("..") == 0 && rmdir("capacity-test") == 0, "release watch directory");
    } else if (argc == 3 && (!strcmp(argv[1], "compare") || !strcmp(argv[1], "compare-tmpfs"))) {
        if (!strcmp(argv[1], "compare-tmpfs")) require(usage().f_type == 0x01021994, "verify tmpfs control");
        compare_io();
        require(chdir("..") == 0 && rmdir("capacity-test") == 0, "release comparison directory");
    } else if (argc == 3 && !strcmp(argv[1], "fill")) {
        fill_small_volume();
        require(chdir("..") == 0 && rmdir("capacity-test") == 0, "reclaim directory");
    } else {
        require(argc == 4 && !strcmp(argv[1], "entries"), "expected entries count");
        char *end;
        unsigned long count = strtoul(argv[3], &end, 10);
        require(*end == 0 && count > 0 && count <= 1000000, "invalid entry count");
        many_files((unsigned)count);
    }
    return 0;
}
