// Reads, writes and closes files in a host directory mounted at argv[1], and
// prints what each call says. host/node/test/direct-host-files.test.ts runs it with
// direct syscalls on and off and compares the output.
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/uio.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static void must(int ok, const char *what) {
    if (!ok) { perror(what); fflush(stdout); exit(1); }
}

static void say(const char *what, long long result) {
    if (result < 0) printf("%s: %s\n", what, strerror(errno));
    else printf("%s: %lld\n", what, result);
}

static void show(const char *what, int fd) {
    struct stat st;
    must(fstat(fd, &st) == 0, "fstat");
    printf("%s: %o %u:%u %lld at %lld\n", what, st.st_mode, st.st_uid, st.st_gid, (long long)st.st_size,
        (long long)lseek(fd, 0, SEEK_CUR));
}

static void take(const char *what, int fd, size_t count) {
    char text[64] = "";
    ssize_t got = read(fd, text, count);
    if (got < 0) say(what, got);
    else printf("%s: %zd '%.*s'\n", what, got, (int)got, text);
}

static void contents(const char *path) {
    int fd = open(path, O_RDONLY);
    must(fd >= 0, path);
    take(path, fd, 60);
    must(close(fd) == 0, "close");
}

static void *close_it(void *fd) {
    take("in a thread", *(int *)fd, 3);
    say("close in a thread", close(*(int *)fd));
    int own = open("text", O_RDONLY);
    must(own >= 0, "open in a thread");
    *(int *)fd = own;
    return NULL;
}

static double now(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec * 1e6 + t.tv_nsec / 1e3;
}

static int measure(int count) {
    // Time each operation, for the documentation.
    static char block[4096];
    struct stat st;
    double start = now();
    for (int i = 0; i < count; i++) close(open("text", O_RDONLY));
    printf("open and close %.1f us\n", (now() - start) / count);
    int fd = open("big", O_RDWR);
#define TIME(what, call) \
    start = now(); for (int i = 0; i < count; i++) must((call) >= 0, what); \
    printf("%s %.1f us\n", what, (now() - start) / count)
    TIME("fstat", fstat(fd, &st));
    TIME("pread 4096", pread(fd, block, sizeof block, (i % 32) * 4096));
    TIME("pwrite 4096", pwrite(fd, block, sizeof block, (i % 32) * 4096));
    return 0;
}

int main(int argc, char **argv) {
    must(argc > 1 && chdir(argv[1]) == 0, "chdir");
    if (argc > 2 && !strcmp(argv[2], "leave")) {
        // Two open files that nothing closes.
        must(open("text", O_RDONLY) >= 0 && open("big", O_RDWR) >= 0, "open");
        printf("opened\n");
        fflush(stdout);
        for (;;) pause();
    }
    if (argc > 2) return measure(atoi(argv[2]));

    int fd = open("text", O_RDONLY);
    must(fd >= 0, "open");
    show("opened", fd);
    take("read", fd, 5);
    take("read more", fd, 60);
    take("read at the end", fd, 5);
    show("at the end", fd);
    say("seek", lseek(fd, 6, SEEK_SET));
    take("read again", fd, 5);
    char text[16] = "";
    say("pread", pread(fd, text, 4, 1));
    printf("pread text '%s'\n", text);
    say("pread past the end", pread(fd, text, 4, 100));
    char first[3], second[3];
    struct iovec parts[2] = {{first, 3}, {second, 3}};
    must(lseek(fd, 0, SEEK_SET) == 0, "lseek");
    say("readv", readv(fd, parts, 2));
    printf("readv text '%.3s' '%.3s'\n", first, second);
    say("write to a file open for reading", write(fd, "x", 1));

    // A copy of the descriptor shares the position, and outlives it.
    int copy = dup(fd);
    must(copy >= 0, "dup");
    take("read the copy", copy, 2);
    must(close(fd) == 0, "close");
    take("the copy after the close", copy, 2);

    // So does a child's, whichever closes it last.
    pid_t child = fork();
    must(child >= 0, "fork");
    if (child == 0) {
        take("in the child", copy, 1);
        must(close(copy) == 0, "close in the child");
        int left = open("text", O_RDONLY);
        must(left >= 0, "open in the child");
        fflush(stdout);
        _exit(0); // `left` is closed by the exit
    }
    int status;
    must(waitpid(child, &status, 0) == child && status == 0, "child");
    must(lseek(copy, 0, SEEK_SET) == 0, "lseek");
    take("after the child", copy, 5);

    // A file stays open for the others after the process that opened it is
    // gone.
    int go[2], done[2];
    must(pipe(go) == 0 && pipe(done) == 0, "pipe");
    fflush(stdout);
    child = fork();
    must(child >= 0, "fork");
    if (child == 0) {
        int opened = open("text", O_RDONLY);
        must(opened >= 0, "open in the child");
        pid_t grandchild = fork();
        must(grandchild >= 0, "fork in the child");
        if (grandchild == 0) {
            char byte;
            must(read(go[0], &byte, 1) == 1, "wait");
            take("in the grandchild", opened, 5);
            say("close in the grandchild", close(opened));
            fflush(stdout);
            must(write(done[1], "", 1) == 1, "tell");
        }
        _exit(0);
    }
    must(waitpid(child, &status, 0) == child && status == 0, "child");
    usleep(100000); // its Worker ends too
    must(write(go[1], "", 1) == 1 && read(done[0], text, 1) == 1, "grandchild");
    for (int i = 0; i < 2; i++) close(go[i]), close(done[i]);

    pthread_t thread;
    must(pthread_create(&thread, NULL, close_it, &copy) == 0 && pthread_join(thread, NULL) == 0, "thread");
    take("opened by the thread", copy, 5);
    must(close(copy) == 0, "close");
    say("close again", close(copy));

    // Writing: in place, past the end, in parts, and appending.
    fd = open("written", O_CREAT | O_EXCL | O_RDWR, 0640);
    must(fd >= 0, "create");
    say("write", write(fd, "hello", 5));
    say("pwrite", pwrite(fd, "J", 1, 0));
    struct iovec more[2] = {{", wo", 4}, {"rld", 3}};
    say("writev", writev(fd, more, 2));
    say("pwrite past the end", pwrite(fd, "!", 1, 14));
    show("written", fd);
    must(ftruncate(fd, 12) == 0, "ftruncate");
    must(lseek(fd, 0, SEEK_SET) == 0, "lseek");
    take("read what was written", fd, 60);
    int end = open("written", O_WRONLY | O_APPEND);
    must(end >= 0, "open to append");
    say("append", write(end, " and", 4));
    say("read a file open for writing", read(end, text, 1));
    must(fcntl(fd, F_SETFL, O_APPEND) == 0, "F_SETFL");
    say("append by flag", write(fd, " more", 5));
    must(close(end) == 0 && close(fd) == 0, "close");
    contents("written");
    fd = open("written", O_WRONLY | O_TRUNC);
    must(fd >= 0 && write(fd, "new", 3) == 3 && close(fd) == 0, "truncate");
    contents("written");

    // A file keeps its bytes without its name, or under another.
    fd = open("written", O_RDONLY);
    must(fd >= 0 && rename("written", "renamed") == 0, "rename");
    show("renamed", fd);
    must(chmod("renamed", 0604) == 0, "chmod");
    show("after chmod", fd);
    must(unlink("renamed") == 0, "unlink");
    take("unlinked", fd, 60);
    show("unlinked", fd);
    must(close(fd) == 0, "close");

    // More bytes than one transfer holds.
    enum { BIG = 300000 };
    unsigned char *bytes = malloc(BIG);
    fd = open("big", O_RDONLY);
    must(fd >= 0 && bytes, "open big");
    size_t total = 0;
    for (ssize_t got; (got = read(fd, bytes + total, BIG - total)) > 0;) total += got;
    unsigned sum = 0;
    for (size_t i = 0; i < total; i++) sum = sum * 31 + bytes[i];
    printf("big: %zu bytes, sum %u\n", total, sum);

    // A shared mapping's changes are read, also through a file opened since,
    // and reach the file after its descriptor is closed.
    must(close(fd) == 0 && (fd = open("big", O_RDWR)) >= 0, "open big to write");
    int before = open("big", O_RDONLY);
    char *map = mmap(NULL, 65536, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    must(map != MAP_FAILED, "mmap");
    memcpy(map + 10, "mapped", 6);
    int since = open("big", O_RDONLY);
    must(pread(before, text, 6, 10) == 6, "pread");
    printf("read before: '%.6s'\n", text);
    must(pread(since, text, 6, 10) == 6, "pread");
    printf("read since: '%.6s'\n", text);
    must(pwrite(fd, "PWRITE", 6, 20) == 6, "pwrite");
    printf("the mapping: '%.6s'\n", map + 20);
    must(close(fd) == 0 && close(before) == 0, "close");
    memcpy(map + 30, "closed", 6);
    must(munmap(map, 65536) == 0, "munmap");
    must(pread(since, text, 6, 30) == 6, "pread");
    printf("after munmap: '%.6s'\n", text);
    must(close(since) == 0, "close");

    // A file opened to read can be mapped too.
    fd = open("text", O_RDONLY);
    map = mmap(NULL, 4096, PROT_READ, MAP_SHARED, fd, 0);
    must(map != MAP_FAILED && close(fd) == 0, "mmap text");
    printf("text mapped: '%.5s'\n", map);
    must(munmap(map, 4096) == 0, "munmap");
    contents("text");

    // The file by its descriptor's name.
    fd = open("text", O_RDONLY);
    char name[32];
    snprintf(name, sizeof name, "/proc/self/fd/%d", fd);
    contents(name);
    printf("open none: %s\n", open("none", O_RDONLY) < 0 ? strerror(errno) : "opened");
    say("read into no memory", read(fd, (void *)0xfffff000, 4));
    // `fd` is closed by the exit.
    return 0;
}
