/*
 * Error answers that gnulib's configure probes found wrong on Kandelo.
 *
 * Running gnulib's probes on Kandelo (instead of guessing) showed calls that
 * succeeded, or failed with the wrong errno, where POSIX is precise.
 * sdk/config.site had seeded "works" for several of them, so gnulib trusted
 * the wrong behavior. Each check names the POSIX rule.
 */
#define _GNU_SOURCE

#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/resource.h>
#include <sys/stat.h>
#include <ulimit.h>
#include <unistd.h>

/* <stdint.h>: each limit has its type's promoted type (C99 7.18.3). On wasm32
 * these types are long, and gnulib's stdint.h probe rejected int constants. */
_Static_assert(_Generic(SIZE_MAX, size_t: 1, default: 0), "SIZE_MAX type");
_Static_assert(_Generic(PTRDIFF_MAX, ptrdiff_t: 1, default: 0), "PTRDIFF_MAX type");
_Static_assert(_Generic(PTRDIFF_MIN, ptrdiff_t: 1, default: 0), "PTRDIFF_MIN type");
_Static_assert(_Generic(INTPTR_MAX, intptr_t: 1, default: 0), "INTPTR_MAX type");
_Static_assert(_Generic(UINTPTR_MAX, uintptr_t: 1, default: 0), "UINTPTR_MAX type");
_Static_assert(SIZE_MAX == (size_t)-1 && PTRDIFF_MIN == -PTRDIFF_MAX - 1, "limit values");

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
    const char *dir = "/tmp/posix-edge-errnos";
    struct rlimit rl;
    gid_t groups[64];

    /* fcntl(F_DUPFD): EINVAL for a negative minimum or one at {OPEN_MAX}. */
    if (getrlimit(RLIMIT_NOFILE, &rl) != 0) {
        perror("getrlimit");
        return 2;
    }
    errno = 0;
    expect_errno(fcntl(0, F_DUPFD, -1), EINVAL, "fcntl(F_DUPFD, -1)");
    errno = 0;
    expect_errno(fcntl(0, F_DUPFD, (int)rl.rlim_cur), EINVAL, "fcntl(F_DUPFD, RLIMIT_NOFILE)");
    errno = 0;
    expect_errno(fcntl(0, F_DUPFD_CLOEXEC, -1), EINVAL, "fcntl(F_DUPFD_CLOEXEC, -1)");

    /* rmdir: a final "." is EINVAL; a final ".." names the parent, which is
     * not empty, so it is ENOTEMPTY. */
    if (mkdir(dir, 0755) != 0 && errno != EEXIST) {
        perror("mkdir");
        return 3;
    }
    errno = 0;
    expect_errno(rmdir("/tmp/posix-edge-errnos/./"), EINVAL, "rmdir(dir/./)");
    errno = 0;
    expect_errno(rmdir("/tmp/posix-edge-errnos/."), EINVAL, "rmdir(dir/.)");
    errno = 0;
    expect_errno(unlinkat(AT_FDCWD, "/tmp/posix-edge-errnos/.", AT_REMOVEDIR), EINVAL,
        "unlinkat(dir/., AT_REMOVEDIR)");
    errno = 0;
    expect_errno(rmdir("/tmp/posix-edge-errnos/.."), ENOTEMPTY, "rmdir(dir/..)");
    if (access(dir, F_OK) != 0) {
        fprintf(stderr, "rmdir with a final \".\" removed the directory\n");
        failures++;
    }
    if (rmdir(dir) != 0) {
        perror("rmdir(dir)");
        failures++;
    }

    /* getgroups: a negative size is smaller than any count (POSIX). A
     * count larger than NGROUPS_MAX is valid and needs no larger buffer. */
    errno = 0;
    expect_errno(getgroups(-1, groups), EINVAL, "getgroups(-1)");
    {
        int count = getgroups(0, NULL);
        int large = getgroups(1000, groups);
        if (count < 0 || large != count) {
            printf("FAIL: getgroups(1000) = %d, getgroups(0) = %d\n", large, count);
            failures++;
        }
    }

    /* futimens on a value that is not a descriptor is EBADF (POSIX). */
    errno = 0;
    expect_errno(futimens(AT_FDCWD, NULL), EBADF, "futimens(AT_FDCWD)");
    errno = 0;
    expect_errno(utimensat(AT_FDCWD, "", NULL, 0), ENOENT, "utimensat(AT_FDCWD, \"\")");

    /* ulimit: commands other than UL_GETFSIZE and UL_SETFSIZE are EINVAL. */
    errno = 0;
    expect_errno(ulimit(4, 0L), EINVAL, "ulimit(4)");
    errno = 0;
    if (ulimit(UL_GETFSIZE) < 0) {
        perror("ulimit(UL_GETFSIZE)");
        failures++;
    }

    if (failures)
        return 1;
    puts("POSIX_EDGE_ERRNOS_PASS");
    return 0;
}
