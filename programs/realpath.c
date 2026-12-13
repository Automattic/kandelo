/* realpath() resolves through the kernel's own namespace walker.
 *
 * Builds a small tree under /tmp and checks the canonical path or the error
 * for each case: relative and absolute symlinks, "..", paths relative to the
 * working directory, a missing directory followed by "..", a trailing slash
 * on a file, a symlink loop, a dangling symlink, an empty path, a path
 * longer than PATH_MAX, and a result realpath() allocates. Prints PASS and
 * exits 0 only if every check holds. */
#include <errno.h>
#include <limits.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

static int failures;
static char long_path[PATH_MAX + 64];

static void expect_path(const char *path, const char *expected) {
    char out[PATH_MAX];
    errno = 0;
    char *result = realpath(path, out);
    if (result != out || strcmp(out, expected) != 0) {
        fprintf(stderr, "realpath(\"%s\"): got %s (errno %d %s), want %s\n", path,
                result ? out : "NULL", errno, strerror(errno), expected);
        failures++;
    }
}

static void expect_errno(const char *what, const char *path, int expected) {
    char out[PATH_MAX];
    errno = 0;
    char *result = realpath(path, out);
    if (result != NULL || errno != expected) {
        fprintf(stderr, "realpath(%s): got %s errno %d (%s), want NULL errno %d (%s)\n", what,
                result ? out : "NULL", errno, strerror(errno), expected, strerror(expected));
        failures++;
    }
}

static void check(int ok, const char *what) {
    if (!ok) {
        fprintf(stderr, "setup: %s: %s\n", what, strerror(errno));
        failures++;
    }
}

int main(void) {
    check(mkdir("/tmp/rp", 0755) == 0, "mkdir /tmp/rp");
    check(mkdir("/tmp/rp/a", 0755) == 0, "mkdir a");
    check(mkdir("/tmp/rp/a/b", 0755) == 0, "mkdir a/b");
    FILE *file = fopen("/tmp/rp/a/b/f", "w");
    check(file != NULL && fclose(file) == 0, "create a/b/f");
    check(symlink("a/b", "/tmp/rp/rel") == 0, "symlink rel");
    check(symlink("/tmp/rp/a", "/tmp/rp/abs") == 0, "symlink abs");
    check(symlink("loop2", "/tmp/rp/loop1") == 0, "symlink loop1");
    check(symlink("loop1", "/tmp/rp/loop2") == 0, "symlink loop2");
    check(symlink("nowhere", "/tmp/rp/dangling") == 0, "symlink dangling");
    if (failures) return 1;

    expect_path("/", "/");
    expect_path("/tmp/rp/a/b/f", "/tmp/rp/a/b/f");
    expect_path("/tmp//rp///a/", "/tmp/rp/a");
    expect_path("/tmp/rp/rel/f", "/tmp/rp/a/b/f");
    expect_path("/tmp/rp/abs/b/../b/f", "/tmp/rp/a/b/f");
    expect_path("/tmp/rp/rel/..", "/tmp/rp/a");

    check(chdir("/tmp/rp/a") == 0, "chdir a");
    expect_path(".", "/tmp/rp/a");
    expect_path("b/f", "/tmp/rp/a/b/f");
    expect_path("../rel", "/tmp/rp/a/b");

    expect_errno("missing/..", "/tmp/rp/missing/..", ENOENT);
    expect_errno("file with trailing slash", "/tmp/rp/a/b/f/", ENOTDIR);
    expect_errno("symlink loop", "/tmp/rp/loop1", ELOOP);
    expect_errno("dangling symlink", "/tmp/rp/dangling", ENOENT);
    expect_errno("empty path", "", ENOENT);
    memset(long_path, 'x', sizeof long_path - 1);
    long_path[0] = '/';
    expect_errno("path longer than PATH_MAX", long_path, ENAMETOOLONG);

    errno = 0;
    if (realpath(NULL, NULL) != NULL || errno != EINVAL) {
        fprintf(stderr, "realpath(NULL): errno %d, want EINVAL\n", errno);
        failures++;
    }

    char *allocated = realpath("../rel/f", NULL);
    if (allocated == NULL || strcmp(allocated, "/tmp/rp/a/b/f") != 0) {
        fprintf(stderr, "realpath(\"../rel/f\", NULL): got %s (errno %d)\n",
                allocated ? allocated : "NULL", errno);
        failures++;
    }
    free(allocated);

    if (failures) return 1;
    puts("PASS");
    return 0;
}
