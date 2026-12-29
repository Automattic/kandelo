// Looks names up in a host directory mounted at argv[1], beside the root file
// system, and prints what each call says. host/node/test/direct-host-lookups.test.ts
// runs it with direct syscalls on and off and compares the output.
#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>

static void show(const char *call, const char *path, int result, const struct stat *st) {
    if (result != 0) printf("%s %s: %s\n", call, path, strerror(errno));
    else printf("%s %s: %o %u:%u %lld ino%s0\n", call, path, st->st_mode, st->st_uid, st->st_gid,
        S_ISDIR(st->st_mode) ? 0LL : (long long)st->st_size, st->st_ino ? "!=" : "==");
}

static void look(const char *path) {
    struct stat st;
    show("lstat", path, lstat(path, &st), &st);
    show("stat", path, stat(path, &st), &st);
    printf("access %s: %s\n", path, access(path, R_OK) ? strerror(errno) : "ok");
    char target[64];
    ssize_t length = readlink(path, target, sizeof target);
    if (length < 0) printf("readlink %s: %s\n", path, strerror(errno));
    else printf("readlink %s: %.*s\n", path, (int)length, target);
    length = readlinkat(AT_FDCWD, path, target, 3);
    if (length >= 0) printf("readlinkat %s: %.*s\n", path, (int)length, target);
}

static void list(const char *path) {
    DIR *dir = opendir(path);
    if (!dir) { printf("opendir %s: %s\n", path, strerror(errno)); return; }
    int entries = 0, mounted = 0;
    for (struct dirent *entry; (entry = readdir(dir)); entries++)
        mounted += !strcmp(entry->d_name, "work");
    closedir(dir);
    printf("list %s: %s, work %d times\n", path, entries > 2 ? "entries" : "empty", mounted);
}

static void must(int ok, const char *what) {
    if (!ok) { perror(what); exit(1); }
}

int main(int argc, char **argv) {
    must(argc > 1 && chdir(argv[1]) == 0, "chdir");
    if (argc > 2) {
        // Time one lookup of each kind, for the documentation.
        const char *paths[] = {"one/two/three/file", "one/two/three/none", "/etc"};
        for (int p = 0; p < 3; p++) {
            struct timespec a, b;
            struct stat st;
            int count = atoi(argv[2]);
            clock_gettime(CLOCK_MONOTONIC, &a);
            for (int i = 0; i < count; i++) lstat(paths[p], &st);
            clock_gettime(CLOCK_MONOTONIC, &b);
            printf("%s %.1f us\n", paths[p],
                ((b.tv_sec - a.tv_sec) * 1e6 + (b.tv_nsec - a.tv_nsec) / 1e3) / count);
            clock_gettime(CLOCK_MONOTONIC, &a);
            for (int i = 0; i < count; i++) free(realpath(paths[p], NULL));
            clock_gettime(CLOCK_MONOTONIC, &b);
            printf("realpath %s %.1f us\n", paths[p],
                ((b.tv_sec - a.tv_sec) * 1e6 + (b.tv_nsec - a.tv_nsec) / 1e3) / count);
        }
        return 0;
    }
    char cwd[256];
    must(getcwd(cwd, sizeof cwd) != NULL, "getcwd");
    printf("cwd %s\n", cwd);

    look(".");
    look("one");
    look("one/two/three/file");
    look("one/two/three/none");
    look("one/none/three");
    look("one/two/three/file/below");
    look("one/two/../../one/two/three/../three/file");
    look("inside");          // -> one/two
    look("inside/three/file");
    look("outside");         // -> /etc
    look("outside/probe-file");
    look("dangling");
    look("loop");
    look("/to-host/three/file"); // a symlink of the root file system into the mount
    look("/etc/probe-file");
    look("/");
    look(cwd);

    // What a guest sets on a host file is kernel state, seen by either path.
    must(chmod("one/two/three/file", 0600) == 0 && chown("one/two/three/file", 12, 34) == 0, "chmod");
    look("one/two/three/file");
    must(rename("one/two/three/file", "one/moved") == 0, "rename");
    look("one/two/three/file");
    look("one/moved");
    must(mkdir("made", 0750) == 0 && symlink("made", "linked") == 0, "mkdir");
    look("linked");

    char *real = realpath("inside/../../one/two/three", NULL);
    printf("realpath %s\n", real ? real : strerror(errno));
    free(real);
    int here = open(".", O_RDONLY | O_DIRECTORY);
    must(here >= 0 && chdir("inside/three") == 0 && getcwd(cwd, sizeof cwd), "chdir inside");
    printf("cwd %s\n", cwd);
    printf("chdir none: %s\n", chdir("none") ? strerror(errno) : "ok");
    printf("chdir file: %s\n", chdir("../../moved") ? strerror(errno) : "ok");
    must(getcwd(cwd, sizeof cwd) != NULL, "getcwd");
    printf("cwd %s\n", cwd);
    must(fchdir(here) == 0 && close(here) == 0 && getcwd(cwd, sizeof cwd), "fchdir");
    printf("cwd %s\n", cwd);

    // Opening: a missing name, an existing file, and creating one.
    printf("open none: %s\n", open("one/none", O_RDONLY) < 0 ? strerror(errno) : "opened");
    char text[8] = "";
    int fd = open("one/moved", O_RDONLY);
    must(fd >= 0 && read(fd, text, 5) == 5, "read");
    close(fd);
    printf("read %s\n", text);
    fd = open("made/new", O_CREAT | O_EXCL | O_WRONLY, 0640);
    must(fd >= 0 && write(fd, "abc", 3) == 3, "create");
    close(fd);
    look("made/new");
    printf("create again: %s\n", open("made/new", O_CREAT | O_EXCL | O_WRONLY, 0640) < 0 ? strerror(errno) : "opened");
    fd = open("made", O_RDONLY | O_DIRECTORY | O_NOFOLLOW);
    struct stat st;
    must(fd >= 0, "open directory");
    show("fstat", "made", fstat(fd, &st), &st);
    show("fstatat", "made/new", fstatat(fd, "new", &st, 0), &st);
    close(fd);

    list("/mnt");
    list("/etc");
    list(".");
    return 0;
}
