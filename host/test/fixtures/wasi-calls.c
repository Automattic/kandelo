/*
 * Makes every call of WASI Preview 1 and checks what it does.
 *
 * It is a WASI program with no libc, in C because C libraries are what most
 * WASI programs reach these calls through. Prints PASS, or the line of the
 * check that failed and the value it got.
 *
 * With the argument "inherited" it checks what only another program can give
 * it (wasi-parent.c): a pipe, sockets and a terminal.
 */
typedef unsigned char u8;
typedef unsigned short u16;
typedef unsigned int u32;
typedef unsigned long long u64;
typedef long long i64;

#define WASI(name) \
    __attribute__((import_module("wasi_snapshot_preview1"), import_name(#name))) u32 name

struct part { void *at; u32 length; };
struct fdstat { u8 type; u16 flags; u64 rights, inheriting; };
struct filestat { u64 dev, ino; u8 type; u64 links, size, accessed, modified, changed; };
struct entry { u64 next, ino; u32 length; u8 type; };
struct prestat { u32 tag, length; };
struct subscription {
    u64 data;
    u8 tag;
    union {
        struct { u32 id; u64 timeout, precision; u16 flags; } clock;
        u32 fd;
    };
};
struct event { u64 data; u16 error; u8 type; u64 bytes; u16 flags; };
_Static_assert(sizeof(struct fdstat) == 24 && sizeof(struct filestat) == 64, "layout");
_Static_assert(sizeof(struct entry) == 24 && sizeof(struct event) == 32, "layout");
_Static_assert(sizeof(struct subscription) == 48, "layout");

WASI(args_sizes_get)(u32 *, u32 *);
WASI(args_get)(char **, char *);
WASI(environ_sizes_get)(u32 *, u32 *);
WASI(environ_get)(char **, char *);
WASI(clock_res_get)(u32, u64 *);
WASI(clock_time_get)(u32, u64, u64 *);
WASI(fd_advise)(u32, u64, u64, u32);
WASI(fd_allocate)(u32, u64, u64);
WASI(fd_close)(u32);
WASI(fd_datasync)(u32);
WASI(fd_fdstat_get)(u32, struct fdstat *);
WASI(fd_fdstat_set_flags)(u32, u32);
WASI(fd_fdstat_set_rights)(u32, u64, u64);
WASI(fd_filestat_get)(u32, struct filestat *);
WASI(fd_filestat_set_size)(u32, u64);
WASI(fd_filestat_set_times)(u32, u64, u64, u32);
WASI(fd_pread)(u32, const struct part *, u32, u64, u32 *);
WASI(fd_prestat_get)(u32, struct prestat *);
WASI(fd_prestat_dir_name)(u32, char *, u32);
WASI(fd_pwrite)(u32, const struct part *, u32, u64, u32 *);
WASI(fd_read)(u32, const struct part *, u32, u32 *);
WASI(fd_readdir)(u32, void *, u32, u64, u32 *);
WASI(fd_renumber)(u32, u32);
WASI(fd_seek)(u32, i64, u32, u64 *);
WASI(fd_sync)(u32);
WASI(fd_tell)(u32, u64 *);
WASI(fd_write)(u32, const struct part *, u32, u32 *);
WASI(path_create_directory)(u32, const char *, u32);
WASI(path_filestat_get)(u32, u32, const char *, u32, struct filestat *);
WASI(path_filestat_set_times)(u32, u32, const char *, u32, u64, u64, u32);
WASI(path_link)(u32, u32, const char *, u32, u32, const char *, u32);
WASI(path_open)(u32, u32, const char *, u32, u32, u64, u64, u32, u32 *);
WASI(path_readlink)(u32, const char *, u32, char *, u32, u32 *);
WASI(path_remove_directory)(u32, const char *, u32);
WASI(path_rename)(u32, const char *, u32, u32, const char *, u32);
WASI(path_symlink)(const char *, u32, u32, const char *, u32);
WASI(path_unlink_file)(u32, const char *, u32);
WASI(poll_oneoff)(const struct subscription *, struct event *, u32, u32 *);
WASI(proc_raise)(u32);
WASI(random_get)(void *, u32);
WASI(sched_yield)(void);
WASI(sock_accept)(u32, u32, u32 *);
WASI(sock_recv)(u32, const struct part *, u32, u32, u32 *, u16 *);
WASI(sock_send)(u32, const struct part *, u32, u32, u32 *);
WASI(sock_shutdown)(u32, u32);
__attribute__((import_module("wasi_snapshot_preview1"), import_name("proc_exit"), noreturn))
void proc_exit(u32);

enum { BADF = 8, EXIST = 20, ILSEQ = 25, INVAL = 28, ISDIR = 31, LOOP = 32, NAMETOOLONG = 37,
       NOENT = 44, NOTDIR = 54, NOTEMPTY = 55, NOTSOCK = 57, PIPE = 64, SPIPE = 70 };
enum { UNKNOWN, BLOCK, CHARACTER, DIRECTORY, FILE, DGRAM, STREAM, LINK };
enum { CREAT = 1, ODIRECTORY = 2, EXCL = 4, TRUNC = 8 };
enum { ROOT = 3, FOLLOW = 1 };
#define READ (1ull << 1)
#define SEEK (1ull << 2)
#define WRITE (1ull << 6)
#define READDIR (1ull << 14)
#define MS 1000000ull

static u32 length_of(const char *text) {
    u32 length = 0;
    while (text[length]) length++;
    return length;
}
#define P(text) text, length_of(text)

static void print(const char *text) {
    struct part part = { (void *)text, length_of(text) };
    u32 written;
    fd_write(1, &part, 1, &written);
}

static void number(u64 value) {
    char digits[21];
    u32 at = 20;
    digits[at] = 0;
    do digits[--at] = '0' + value % 10; while (value /= 10);
    print(digits + at);
}

static void expect(u32 line, u64 value, u64 wanted) {
    if (value == wanted) return;
    print("line ");
    number(line);
    print(": ");
    number(value);
    print(" instead of ");
    number(wanted);
    print("\n");
    proc_exit(1);
}
#define IS(value, wanted) expect(__LINE__, (value), (wanted))
#define OK(call) IS(call, 0)
#define YES(value) IS(!!(value), 1)

static int same(const char *a, const char *b, u32 length) {
    for (u32 i = 0; i < length; i++)
        if (a[i] != b[i]) return 0;
    return 1;
}

static char big[200000], back[200000];
static u32 directory;

static u32 open_at(u32 from, const char *name, u32 oflags, u64 rights) {
    u32 fd = 0;
    OK(path_open(from, FOLLOW, P(name), oflags, rights, ~0ull, 0, &fd));
    return fd;
}

/* Returns the number of arguments. */
static u32 metadata(void) {
    u32 arguments, count, bytes;
    static char *list[64], text[4096];
    OK(args_sizes_get(&arguments, &bytes));
    OK(args_get(list, text));
    YES(same(list[0], "wasi-calls", 11));
    IS(list[arguments - 1] + length_of(list[arguments - 1]) + 1 - text, bytes);
    OK(environ_sizes_get(&count, &bytes));
    YES(count < 64 && bytes <= sizeof text);
    OK(environ_get(list, text));
    if (count) IS(list[count - 1] + length_of(list[count - 1]) + 1 - text, bytes);
    if (arguments == 2) {
        IS(count, 1);
        YES(same(list[0], "WASI=calls", 11));
    }
    return arguments;
}

static void root(void) {
    struct prestat found = { 9, 9 };
    char name[2] = { 0, 'x' };
    OK(fd_prestat_get(ROOT, &found));
    IS(found.tag, 0);
    IS(found.length, 1);
    OK(fd_prestat_dir_name(ROOT, name, 1));
    YES(name[0] == '/' && name[1] == 'x');
    IS(fd_prestat_get(ROOT + 1, &found), BADF);
}

static void paths(void) {
    struct filestat status;
    u32 fd, used;
    char target[64];
    OK(path_create_directory(ROOT, P("tmp/wasi-calls")));
    IS(path_create_directory(ROOT, P("tmp/wasi-calls")), EXIST);
    directory = open_at(ROOT, "tmp/wasi-calls", ODIRECTORY, READDIR);

    /* A path starts at the directory it comes with. */
    fd = open_at(directory, "file", CREAT | EXCL, READ | WRITE);
    OK(fd_close(fd));
    OK(path_filestat_get(ROOT, FOLLOW, P("tmp/wasi-calls/file"), &status));
    IS(status.type, FILE);
    IS(path_filestat_get(ROOT, FOLLOW, P("file"), &status), NOENT);
    OK(path_create_directory(directory, P("inner")));
    OK(path_rename(directory, P("file"), directory, P("inner/file")));
    IS(path_remove_directory(directory, P("inner")), NOTEMPTY);
    IS(path_unlink_file(directory, P("file")), NOENT);

    /* Links are followed only if the program says so. */
    OK(path_symlink(P("inner/file"), directory, P("link")));
    OK(path_filestat_get(directory, FOLLOW, P("link"), &status));
    IS(status.type, FILE);
    OK(path_filestat_get(directory, 0, P("link"), &status));
    IS(status.type, LINK);
    IS(path_open(directory, 0, P("link"), 0, READ, 0, 0, &fd), LOOP);
    OK(path_readlink(directory, P("link"), target, sizeof target, &used));
    IS(used, 10);
    YES(same(target, "inner/file", 10));
    OK(path_readlink(directory, P("link"), target, 5, &used));
    IS(used, 5);
    OK(path_link(directory, 0, P("inner/file"), directory, P("hard")));
    OK(path_filestat_get(directory, 0, P("hard"), &status));
    IS(status.links, 2);

    OK(path_filestat_set_times(directory, FOLLOW, P("link"), 5000000007ull, 9000000011ull, 1 | 4));
    OK(path_filestat_get(directory, 0, P("hard"), &status));
    IS(status.accessed, 5000000007ull);
    IS(status.modified, 9000000011ull);

    /* What the kernel cannot have as a path. */
    IS(path_unlink_file(directory, "", 0), NOENT);
    IS(path_unlink_file(directory, "a\0b", 3), INVAL);
    IS(path_unlink_file(directory, big, 5000), NAMETOOLONG);

    OK(path_unlink_file(directory, P("link")));
    OK(path_unlink_file(directory, P("hard")));
    OK(path_unlink_file(directory, P("inner/file")));
    OK(path_remove_directory(directory, P("inner")));
}

static void files(void) {
    struct fdstat state;
    struct filestat status;
    struct part part = { "text", 4 };
    u32 done;
    u64 at;

    u32 fd = open_at(directory, "file", CREAT, WRITE);
    OK(fd_fdstat_get(fd, &state));
    IS(state.type, FILE);
    IS(state.flags, 0);
    IS(state.rights & (READ | WRITE | SEEK), WRITE | SEEK);
    IS(fd_read(fd, &part, 1, &done), BADF);

    /* More than a channel holds, in two parts. */
    for (u32 i = 0; i < sizeof big; i++) big[i] = i * 7 + i / 256;
    struct part halves[2] = { { big, 70000 }, { big + 70000, 130000 } };
    for (at = 0; at < sizeof big; at += done) {
        /* One call may write less. */
        u32 first = at < 70000 ? 70000 - at : 0;
        halves[0] = (struct part){ big + at, first };
        halves[1] = (struct part){ big + at + first, sizeof big - at - first };
        OK(fd_pwrite(fd, halves, 2, at + 10, &done));
        YES(done > 0);
    }
    OK(fd_filestat_get(fd, &status));
    IS(status.size, sizeof big + 10);
    OK(fd_tell(fd, &at));
    IS(at, 0);
    OK(fd_write(fd, &part, 1, &done));
    IS(done, 4);
    OK(fd_fdstat_set_flags(fd, 1));
    OK(fd_fdstat_get(fd, &state));
    IS(state.flags, 1);
    OK(fd_write(fd, &part, 1, &done));
    OK(fd_tell(fd, &at));
    IS(at, sizeof big + 14);
    OK(fd_sync(fd));
    OK(fd_datasync(fd));
    OK(fd_close(fd));

    /* A file opened to read cannot be written. */
    fd = open_at(directory, "file", 0, READ);
    OK(fd_fdstat_get(fd, &state));
    IS(state.rights & (READ | WRITE), READ);
    IS(fd_write(fd, &part, 1, &done), BADF);
    for (at = 0; at < sizeof back; at += done) {
        struct part rest = { back + at, sizeof back - at };
        OK(fd_pread(fd, &rest, 1, at + 10, &done));
        YES(done > 0);
    }
    YES(same(big, back, sizeof big));
    struct part four = { back, 4 };
    OK(fd_read(fd, &four, 1, &done));
    YES(done == 4 && same(back, "text", 4));
    OK(fd_seek(fd, -4, 2, &at));
    IS(at, sizeof big + 10);
    IS(fd_seek(fd, 0, 3, &at), INVAL);
    OK(fd_advise(fd, 0, 0, 0));
    IS(fd_advise(fd, 0, 0, 6), INVAL);
    IS(fd_advise(99, 0, 0, 0), BADF);
    OK(fd_fdstat_set_rights(fd, READ, READ));
    IS(sock_shutdown(fd, 1), NOTSOCK);
    OK(fd_close(fd));

    fd = open_at(directory, "file", TRUNC, READ);
    OK(fd_filestat_set_size(fd, 1000));
    OK(fd_allocate(fd, 1000, 500));
    OK(fd_filestat_set_times(fd, 0, 3000000001ull, 2 | 4));
    IS(fd_filestat_set_times(fd, 0, 0, 3), INVAL);
    OK(fd_filestat_get(fd, &status));
    IS(status.size, 1500);
    IS(status.modified, 3000000001ull);
    YES(status.accessed > status.modified);
    OK(fd_close(fd));
    IS(fd_close(fd), BADF);
    IS(path_open(directory, 0, P("file"), ODIRECTORY, READ, 0, 0, &fd), NOTDIR);
    IS(path_open(ROOT, 0, P("tmp"), 0, WRITE, 0, 0, &fd), ISDIR);
    OK(path_unlink_file(directory, P("file")));
}

/* Read the whole directory into `room` bytes at a time, as C libraries do. */
static void list(u32 room) {
    enum { FILES = 60 };
    u8 seen[FILES] = { 0 };
    char name[16] = "entry-..-name";
    u32 used, dots = 0;
    for (u32 i = 0; i < FILES; i++) {
        name[6] = '0' + i / 10;
        name[7] = '0' + i % 10;
        OK(fd_close(open_at(directory, name, CREAT, WRITE)));
    }
    u64 cookie = 0;
    do {
        OK(fd_readdir(directory, back, room, cookie, &used));
        for (u32 at = 0; at + sizeof(struct entry) <= used;) {
            struct entry entry;
            __builtin_memcpy(&entry, back + at, sizeof entry);
            at += sizeof entry;
            if (at + entry.length > used) break;
            if (back[at] == '.') {
                IS(entry.type, DIRECTORY);
                dots++;
            } else {
                IS(entry.length, 13);
                IS(entry.type, FILE);
                u32 i = (back[at + 6] - '0') * 10 + back[at + 7] - '0';
                YES(i < FILES);
                IS(seen[i]++, 0);
            }
            at += entry.length;
            cookie = entry.next;
        }
    } while (used == room);
    IS(dots, 2);
    for (u32 i = 0; i < FILES; i++) {
        IS(seen[i], 1);
        name[6] = '0' + i / 10;
        name[7] = '0' + i % 10;
        OK(path_unlink_file(directory, name, 13));
    }
}

static u64 now(u32 clock) {
    u64 time;
    OK(clock_time_get(clock, 1, &time));
    return time;
}

static struct subscription timer(u64 data, u32 clock, u64 timeout, u16 flags) {
    struct subscription wait = { .data = data, .tag = 0 };
    wait.clock.id = clock;
    wait.clock.timeout = timeout;
    wait.clock.flags = flags;
    return wait;
}

static struct subscription file(u64 data, u8 tag, u32 fd) {
    struct subscription wait = { .data = data, .tag = tag };
    wait.fd = fd;
    return wait;
}

static void time(void) {
    struct subscription waits[3];
    struct event events[3];
    u64 resolution, start;
    u32 count;
    for (u32 clock = 0; clock < 4; clock++) {
        OK(clock_res_get(clock, &resolution));
        YES(resolution > 0 && resolution < 1000 * MS);
        now(clock);
    }
    IS(clock_time_get(4, 1, &start), INVAL);
    YES(now(0) > 1700000000ull * 1000 * MS);
    IS(poll_oneoff(waits, events, 0, &count), INVAL);

    start = now(1);
    waits[0] = timer(7, 1, 20 * MS, 0);
    OK(poll_oneoff(waits, events, 1, &count));
    YES(now(1) - start >= 20 * MS);
    YES(count == 1 && events[0].data == 7 && events[0].type == 0 && events[0].error == 0);

    /* The earliest of several, some of them at a time of a clock. */
    start = now(1);
    waits[0] = timer(1, 1, 3600000 * MS, 0);
    waits[1] = timer(2, 1, start + 30 * MS, 1);
    waits[2] = timer(3, 0, now(0) + 3600000 * MS, 1);
    OK(poll_oneoff(waits, events, 3, &count));
    YES(now(1) - start >= 30 * MS);
    YES(count == 1 && events[0].data == 2);

    /* A file is always ready, and says how much there is to read. */
    u32 fd = open_at(directory, "ready", CREAT, READ | WRITE);
    OK(fd_filestat_set_size(fd, 42));
    waits[0] = timer(1, 1, 3600000 * MS, 0);
    waits[1] = file(2, 1, fd);
    waits[2] = file(3, 2, fd);
    OK(poll_oneoff(waits, events, 3, &count));
    IS(count, 2);
    YES(events[0].data == 2 && events[0].type == 1 && events[0].error == 0);
    IS(events[0].bytes, 42);
    YES(events[1].data == 3 && events[1].type == 2 && events[1].error == 0);
    OK(fd_close(fd));
    OK(poll_oneoff(waits + 1, events, 1, &count));
    YES(count == 1 && events[0].error == BADF);
    OK(path_unlink_file(directory, P("ready")));
}

static void devices(void) {
    struct fdstat state;
    /* A terminal is a character device that cannot seek. */
    u32 fd = open_at(ROOT, "dev/null", 0, READ | WRITE);
    OK(fd_fdstat_get(fd, &state));
    IS(state.type, CHARACTER);
    IS(state.rights & SEEK, SEEK);
    OK(fd_close(fd));
    fd = open_at(ROOT, "dev/ptmx", 0, READ | WRITE);
    OK(fd_fdstat_get(fd, &state));
    IS(state.type, CHARACTER);
    IS(state.rights & SEEK, 0);
    OK(fd_close(fd));
}

static void process(void) {
    struct prestat found;
    struct filestat status;
    u32 zeros = 0;
    OK(random_get(big, sizeof big));
    for (u32 i = 0; i < sizeof big; i++) zeros += big[i] == 0;
    YES(zeros > 300 && zeros < 2000);
    OK(sched_yield());
    /* SIGCHLD, which is ignored. Its number elsewhere ends the program. */
    OK(proc_raise(16));
    IS(proc_raise(31), INVAL);

    /* `/` can move, and be closed. */
    OK(fd_renumber(ROOT, 9));
    IS(fd_prestat_get(ROOT, &found), BADF);
    OK(fd_prestat_get(9, &found));
    OK(path_filestat_get(9, FOLLOW, P("tmp"), &status));
    IS(status.type, DIRECTORY);
    OK(fd_close(directory));
    OK(path_remove_directory(9, P("tmp/wasi-calls")));
    IS(fd_renumber(99, 9), BADF);
    OK(fd_close(9));
    IS(fd_prestat_get(9, &found), BADF);
}

/* 4 and 5: connected stream sockets. 6: a datagram socket. 7: a socket that
 * listens, with one connection waiting. 8: a pipe to read, whose other end is
 * 9. 0 is a terminal. */
static void inherited(void) {
    struct fdstat state;
    struct filestat status;
    struct part part = { "sockets", 7 }, small = { back, 3 }, room = { back, 100 };
    struct subscription wait;
    struct event event;
    u32 done, fd, count;
    u16 flags;
    OK(fd_fdstat_get(0, &state));
    IS(state.type, CHARACTER);
    IS(state.rights & SEEK, 0);
    OK(fd_fdstat_get(4, &state));
    IS(state.type, STREAM);
    OK(fd_filestat_get(6, &status));
    IS(status.type, DGRAM);
    /* WASI has no type for a pipe, and it is no terminal. */
    OK(fd_fdstat_get(8, &state));
    IS(state.type, UNKNOWN);

    OK(sock_send(4, &part, 1, 0, &done));
    IS(done, 7);
    OK(sock_recv(5, &small, 1, 1, &done, &flags));
    YES(done == 3 && flags == 0 && same(back, "soc", 3));
    wait = file(1, 1, 5);
    OK(poll_oneoff(&wait, &event, 1, &count));
    IS(event.bytes, 7);
    OK(sock_recv(5, &room, 1, 0, &done, &flags));
    YES(done == 7 && same(back, "sockets", 7));

    /* A side that is shut down: 1 is receiving, 2 sending. */
    OK(sock_shutdown(4, 2));
    OK(sock_recv(5, &room, 1, 0, &done, &flags));
    IS(done, 0);
    OK(sock_send(5, &part, 1, 0, &done));
    IS(sock_shutdown(4, 0), INVAL);
    OK(fd_close(4));
    /* An error, not the end of the program. */
    IS(sock_send(5, &part, 1, 0, &done), PIPE);

    OK(sock_accept(7, 4, &fd));
    OK(fd_fdstat_get(fd, &state));
    YES(state.type == STREAM && state.flags == 4);
    IS(sock_recv(fd, &room, 1, 0, &done, &flags), 6);

    OK(fd_write(9, &part, 1, &done));
    OK(fd_close(9));
    wait = file(1, 1, 8);
    OK(poll_oneoff(&wait, &event, 1, &count));
    YES(event.bytes == 7 && event.flags == 1);
    OK(fd_read(8, &room, 1, &done));
    IS(done, 7);
    IS(fd_seek(8, 0, 0, &(u64){ 0 }), SPIPE);
}

__attribute__((export_name("_start"))) void _start(void) {
    if (metadata() == 2) {
        inherited();
        print("PASS\n");
        proc_exit(23);
    }
    root();
    paths();
    files();
    list(1000);
    list(sizeof back);
    list(40);
    time();
    devices();
    process();
    print("PASS\n");
    /* Returning from `_start` ends the program with 0. */
}
