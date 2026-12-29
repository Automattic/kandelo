// Creates, renames, links and removes entries of a host directory mounted at
// argv[1] and changes their modes, owners and times, and prints what each call
// says and leaves. host/node/test/direct-host-changes.test.ts runs it with direct
// syscalls on and off and compares the output.
#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/un.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static void must(int ok, const char *what) {
    if (!ok) { perror(what); fflush(stdout); exit(1); }
}

static int say(const char *what, long result) {
    if (result < 0) printf("%s: %s\n", what, strerror(errno));
    else printf("%s: %ld\n", what, result);
    return (int)result;
}
#define SAY(call) say(#call, call)

static void show(const char *name) {
    struct stat st;
    if (lstat(name, &st) != 0) { printf("  %s: %s\n", name, strerror(errno)); return; }
    printf("  %s: %o %u:%u links %d size %lld", name, st.st_mode, st.st_uid, st.st_gid,
        S_ISDIR(st.st_mode) ? 0 : (int)st.st_nlink, S_ISDIR(st.st_mode) ? 0LL : (long long)st.st_size);
    if (st.st_mtime < 1000000000) printf(" at %lld.%03ld and %lld", (long long)st.st_mtime, st.st_mtim.tv_nsec / 1000000,
        (long long)st.st_atime);
    char target[64];
    ssize_t length = S_ISLNK(st.st_mode) ? readlink(name, target, sizeof target) : -1;
    if (length >= 0) printf(" -> %.*s", (int)length, target);
    printf("\n");
}

static void contents(const char *name) {
    char text[64];
    int fd = open(name, O_RDONLY);
    ssize_t got = fd < 0 ? -1 : read(fd, text, sizeof text);
    printf("  %s has '%.*s'\n", name, (int)(got < 0 ? 0 : got), text);
    if (fd >= 0) close(fd);
}

static void put(const char *name, const char *text) {
    int fd = open(name, O_CREAT | O_TRUNC | O_WRONLY, 0644);
    must(fd >= 0 && write(fd, text, strlen(text)) == (ssize_t)strlen(text) && close(fd) == 0, name);
}

static void creating(void) {
    int fd = SAY(open("made", O_CREAT | O_EXCL | O_RDWR, 0666) >= 0 ? 0 : -1);
    show("made");
    SAY(open("made", O_CREAT | O_EXCL | O_RDWR, 0666));
    umask(077);
    must((fd = open("private", O_CREAT | O_WRONLY, 0666)) >= 0, "private");
    umask(022);
    show("private");
    SAY(write(fd, "private words", 13));
    SAY(ftruncate(fd, 7));
    SAY(ftruncate(fd, 9));
    show("private");
    SAY(ftruncate(fd, -1));
    SAY(fchmod(fd, 0751));
    show("private");
    struct timespec times[2] = {{123456789, 0}, {234567890, 500000000}};
    SAY(futimens(fd, times));
    show("private");
    SAY(fchown(fd, 12, 34));
    show("private");
    close(fd);
    put("private", "again");
    show("private");
    contents("private");
    // Neither creating nor truncating needs write permission on the file.
    must((fd = open("readonly", O_CREAT | O_TRUNC | O_RDWR, 0400)) >= 0, "readonly");
    SAY(write(fd, "x", 1));
    close(fd);
    show("readonly");
    must((fd = open("readonly", O_RDONLY | O_TRUNC)) >= 0, "truncate by reading");
    SAY(ftruncate(fd, 5));
    close(fd);
    show("readonly");
    must((fd = open("log", O_CREAT | O_APPEND | O_WRONLY, 0644)) >= 0, "log");
    SAY(write(fd, "one ", 4));
    must(lseek(fd, 0, SEEK_SET) == 0, "lseek");
    SAY(write(fd, "two", 3));
    close(fd);
    must((fd = open("log", O_RDWR)) >= 0 && fcntl(fd, F_SETFL, O_APPEND) == 0, "log");
    SAY(write(fd, " three", 6));
    SAY(write(fd, " four", 5));
    close(fd);
    contents("log");
    SAY(open("none/made", O_CREAT | O_WRONLY, 0644));
    SAY(open("made/below", O_CREAT | O_WRONLY, 0644));
    SAY(open(".", O_WRONLY));
}

static void directories(void) {
    SAY(mkdir("dir", 0777));
    SAY(mkdir("dir", 0777));
    SAY(mkdir("dir/sub", 01700));
    SAY(mkdirat(AT_FDCWD, "dir/other/", 0750));
    SAY(mkdir("none/sub", 0777));
    show("dir");
    show("dir/sub");
    show("dir/other");
    int dir = open("dir", O_RDONLY | O_DIRECTORY);
    must(dir >= 0, "dir");
    SAY(mkdirat(dir, "at", 0700));
    int fd = openat(dir, "file", O_CREAT | O_WRONLY, 0640);
    must(fd >= 0 && close(fd) == 0, "openat");
    SAY(fchmodat(dir, "file", 04711, 0));
    SAY(fchownat(dir, "file", 5, -1, 0));
    show("dir/file");
    SAY(rmdir("dir"));
    SAY(rmdir("dir/file"));
    SAY(unlink("dir/sub"));
    SAY(rmdir("dir/sub"));
    SAY(rmdir("dir/sub"));
    SAY(unlinkat(dir, "other", AT_REMOVEDIR));
    SAY(rmdir("dir/at/."));
    SAY(renameat(dir, "at", AT_FDCWD, "moved"));
    SAY(linkat(dir, "file", dir, "same", 0));
    SAY(symlinkat("file", dir, "link"));
    show("dir/link");
    SAY(unlinkat(dir, "file", 0));
    show("dir/same");
    SAY(unlinkat(dir, "none", 0));
    close(dir);
    show("moved");
}

static void names(void) {
    put("a", "first");
    put("b", "second");
    SAY(chmod("a", 0600));
    SAY(chown("a", 7, 8));
    SAY(link("a", "a2"));
    SAY(link("a", "b"));
    show("a2");
    SAY(rename("a", "a2"));
    SAY(rename("a", "b"));
    show("a");
    show("b");
    contents("b");
    SAY(rename("none", "c"));
    SAY(rename("b", "dir"));
    SAY(rename("dir", "b"));
    SAY(rename("dir", "dir/inside"));
    SAY(rename("dir", "renamed"));
    show("renamed/same");
    SAY(symlink("b", "to-b"));
    SAY(symlink("b", "to-b"));
    SAY(symlink("nowhere", "dangling"));
    show("to-b");
    SAY(chmod("to-b", 0640));
    SAY(chmod("dangling", 0640));
    SAY(lchown("to-b", 1, 2));
    show("to-b");
    show("b");
    struct timespec times[2] = {{100, 0}, {200, 250000000}}, omit[2] = {{0, UTIME_OMIT}, {300, 0}};
    SAY(utimensat(AT_FDCWD, "to-b", times, AT_SYMLINK_NOFOLLOW));
    SAY(utimensat(AT_FDCWD, "b", times, 0));
    SAY(utimensat(AT_FDCWD, "to-b", omit, 0));
    show("to-b");
    show("b");
    SAY(utimensat(AT_FDCWD, "b", NULL, 0));
    show("b");
    SAY(open("dangling", O_CREAT | O_WRONLY, 0644) >= 0 ? 0 : -1);
    show("nowhere");
    SAY(unlink("dangling"));
    SAY(unlink("to-b"));
    SAY(unlink("b"));
    show("b");
    show("a2");
}

// These have a kernel object with the name.
static void special(void) {
    SAY(mkfifo("fifo", 0620));
    SAY(chmod("fifo", 0604));
    SAY(rename("fifo", "pipe"));
    show("pipe");
    int fd = open("pipe", O_RDWR);
    must(fd >= 0, "pipe");
    SAY(write(fd, "x", 1));
    close(fd);
    SAY(unlink("pipe"));
    show("pipe");
    int listener = socket(AF_UNIX, SOCK_STREAM, 0);
    struct sockaddr_un address = {AF_UNIX, "socket"};
    SAY(bind(listener, (void *)&address, sizeof address));
    SAY(listen(listener, 1));
    must(mkdir("sockets", 0755) == 0, "sockets");
    SAY(rename("socket", "sockets/s"));
    SAY(rename("sockets", "elsewhere"));
    strcpy(address.sun_path, "elsewhere/s");
    int client = socket(AF_UNIX, SOCK_STREAM, 0);
    SAY(connect(client, (void *)&address, sizeof address));
    SAY(unlink("elsewhere/s"));
    close(client);
    client = socket(AF_UNIX, SOCK_STREAM, 0);
    SAY(connect(client, (void *)&address, sizeof address));
    close(client);
    close(listener);
    SAY(rmdir("elsewhere"));
}

// The root file system and the scratch mount are the kernel's.
static void elsewhere(void) {
    put("here", "x");
    SAY(rename("here", "/tmp/here"));
    SAY(link("here", "/srv/here"));
    SAY(mkdir("/tmp/dir", 0711));
    SAY(mkdir("/srv/dir", 0711));
    put("/srv/dir/file", "root");
    put("/tmp/dir/file", "scratch");
    SAY(rename("/srv/dir/file", "/srv/dir/other"));
    SAY(rename("/tmp/dir/file", "/tmp/dir/other"));
    SAY(chmod("/srv/dir/other", 0600));
    SAY(chmod("/tmp/dir/other", 0600));
    show("/srv/dir/other");
    show("/tmp/dir/other");
    SAY(unlink("/srv/dir/other"));
    SAY(unlink("/tmp/dir/other"));
    SAY(rmdir("/srv/dir"));
    SAY(rmdir("/tmp/dir"));
    SAY(mkdir("/proc/dir", 0711));
    SAY(unlink("/dev/null"));
    SAY(rmdir("/mnt/work"));
}

static void refused(void) {
    // Someone else may not change what they do not own.
    must(mkdir("locked", 0755) == 0 && mkdir("sticky", 0755) == 0 && chmod("sticky", 01777) == 0, "mkdir");
    put("locked/file", "x");
    put("sticky/file", "x");
    fflush(stdout);
    pid_t child = fork();
    must(child >= 0, "fork");
    if (child == 0) {
        must(setgid(2000) == 0 && setuid(2000) == 0, "setuid");
        SAY(unlink("locked/file"));
        SAY(mkdir("locked/dir", 0777));
        SAY(open("locked/new", O_CREAT | O_WRONLY, 0666));
        SAY(chmod("locked/file", 0666));
        SAY(chown("locked/file", 2000, 2000));
        SAY(unlink("sticky/file"));
        SAY(rename("sticky/file", "sticky/other"));
        SAY(mkdir("sticky/mine", 0700));
        show("sticky/mine");
        SAY(rmdir("sticky/mine"));
        fflush(stdout);
        _exit(0);
    }
    int status;
    must(waitpid(child, &status, 0) == child && status == 0, "child");
}

static void mapped(void) {
    // A file with a shared mapping keeps its bytes with its name gone.
    put("map", "mapped bytes");
    int fd = open("map", O_RDWR);
    char *map = mmap(NULL, 65536, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    must(map != MAP_FAILED, "mmap");
    memcpy(map, "MAPPED", 6);
    SAY(rename("map", "map2"));
    put("beside", "beside");
    SAY(ftruncate(fd, 9));
    contents("map2");
    contents("beside");
    SAY(unlink("map2"));
    must(munmap(map, 65536) == 0, "munmap");
    char text[16];
    SAY(pread(fd, text, 16, 0));
    close(fd);
}

static void *make_many(void *name) {
    // One file of each thread at a time, all in one directory.
    char path[64], other[64];
    for (int i = 0; i < 40; i++) {
        snprintf(path, sizeof path, "many/%s%d", (char *)name, i);
        snprintf(other, sizeof other, "many/%s-%d", (char *)name, i);
        put(path, path);
        must(rename(path, other) == 0 && chmod(other, 0600) == 0, "rename");
        if (i % 2) must(unlink(other) == 0, "unlink");
    }
    return NULL;
}

static double now(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec * 1e6 + t.tv_nsec / 1e3;
}

static int measure(int count) {
    // Time each operation, for the documentation.
    char name[32], other[32];
    double start;
#define EACH(what, call) \
    start = now(); \
    for (int i = 0; i < count; i++) { \
        snprintf(name, sizeof name, "f%d", i); \
        snprintf(other, sizeof other, "g%d", i); \
        must((call) >= 0, what); \
    } \
    printf("%s %.1f us\n", what, (now() - start) / count)
    EACH("create and close", close(open(name, O_CREAT | O_EXCL | O_WRONLY, 0644)));
    EACH("chmod", chmod(name, 0600));
    EACH("utimensat", utimensat(AT_FDCWD, name, NULL, 0));
    EACH("rename", rename(name, other));
    EACH("link", link(other, name));
    EACH("unlink", unlink(name));
    EACH("symlink", symlink(other, name));
    EACH("unlink again", unlink(name) + unlink(other));
    EACH("mkdir", mkdir(name, 0755));
    EACH("rmdir", rmdir(name));
    return 0;
}

int main(int argc, char **argv) {
    must(argc > 1 && chdir(argv[1]) == 0, "chdir");
    if (argc > 2) return measure(atoi(argv[2]));
    creating();
    directories();
    names();
    special();
    elsewhere();
    refused();
    mapped();
    must(mkdir("many", 0755) == 0, "many");
    pthread_t threads[4];
    char *names[] = {"w", "x", "y", "z"};
    for (int i = 0; i < 4; i++) must(pthread_create(&threads[i], NULL, make_many, names[i]) == 0, "thread");
    for (int i = 0; i < 4; i++) must(pthread_join(threads[i], NULL) == 0, "join");
    return 0;
}
