/*
 * Empty-path behavior of the *at() calls, through musl and the kernel.
 *
 * An empty name is ENOENT before dirfd is examined, so a descriptor for a
 * regular file reports ENOENT rather than ENOTDIR. readlinkat() is the
 * exception: since Linux 2.6.39 an empty path names the object dirfd refers
 * to, and one that is not a symlink is ENOENT. gnulib's
 * fchmodat(AT_SYMLINK_NOFOLLOW) emulation, which GNU `chmod -R` reaches for
 * every file, opens the file O_PATH|O_NOFOLLOW and probes it with
 * readlinkat(fd, ""); ENOTDIR there made it fail every regular file.
 */
#define _GNU_SOURCE

#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

static int failures;

static void expect_errno(long rc, int expected, const char *step)
{
    if (rc == -1 && errno == expected)
        return;
    fprintf(stderr, "%s: rc=%ld errno=%d (%s), expected %d (%s)\n",
        step, rc, errno, strerror(errno), expected, strerror(expected));
    failures++;
}

int main(void)
{
    const char *dir = "/tmp/at-empty-path";
    const char *file = "/tmp/at-empty-path/file";
    char buf[64];
    struct stat st;

    if (mkdir(dir, 0755) != 0 && errno != EEXIST) {
        perror("mkdir");
        return 1;
    }
    int file_fd = open(file, O_CREAT | O_RDWR | O_TRUNC, 0644);
    int dir_fd = open(dir, O_RDONLY | O_DIRECTORY);
    int path_fd = open(file, O_PATH | O_NOFOLLOW | O_CLOEXEC);
    if (file_fd < 0 || dir_fd < 0 || path_fd < 0) {
        perror("open");
        return 2;
    }

    int fds[] = { file_fd, dir_fd, path_fd };
    for (unsigned i = 0; i < sizeof fds / sizeof fds[0]; i++) {
        errno = 0;
        expect_errno(readlinkat(fds[i], "", buf, sizeof buf), ENOENT, "readlinkat(fd, \"\")");
        errno = 0;
        expect_errno(fchmodat(fds[i], "", 0600, 0), ENOENT, "fchmodat(fd, \"\")");
        errno = 0;
        expect_errno(faccessat(fds[i], "", F_OK, 0), ENOENT, "faccessat(fd, \"\")");
        errno = 0;
        expect_errno(openat(fds[i], "", O_RDONLY), ENOENT, "openat(fd, \"\")");
    }
    errno = 0;
    expect_errno(readlinkat(AT_FDCWD, "", buf, sizeof buf), ENOENT, "readlinkat(AT_FDCWD, \"\")");
    errno = 0;
    expect_errno(readlinkat(9999, "", buf, sizeof buf), EBADF, "readlinkat(bad fd, \"\")");

    /* A non-empty relative name still needs a directory descriptor. */
    errno = 0;
    expect_errno(fchmodat(file_fd, "name", 0600, 0), ENOTDIR, "fchmodat(file fd, \"name\")");
    errno = 0;
    expect_errno(readlinkat(file_fd, "name", buf, sizeof buf), ENOTDIR, "readlinkat(file fd, \"name\")");

    /* fchmodat(AT_SYMLINK_NOFOLLOW) changes a regular file. */
    if (fchmodat(dir_fd, "file", 0600, AT_SYMLINK_NOFOLLOW) != 0 ||
        stat(file, &st) != 0 || (st.st_mode & 07777) != 0600) {
        perror("fchmodat AT_SYMLINK_NOFOLLOW");
        failures++;
    }

    close(path_fd);
    close(dir_fd);
    close(file_fd);
    if (failures)
        return 3;
    puts("AT_EMPTY_PATH_PASS");
    return 0;
}
