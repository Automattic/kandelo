/*
 * The facts behind sdk/config.site's gl_cv_func_fchmodat_works=yes seed.
 *
 * gnulib's m4/fchmodat.m4 decides with a run test, which a cross build cannot
 * execute, so its guess is "no" and gnulib replaces fchmodat with an emulation
 * built on Linux O_PATH|O_NOFOLLOW symlink descriptors. POSIX gives
 * O_NOFOLLOW on a symlink ELOOP, which is what Kandelo returns, so that
 * emulation failed `chmod -R` on every symlink. The seed is truthful only
 * while Kandelo passes the probe; this program is that probe, copied from
 * gnulib (coreutils 9.6), plus the POSIX symlink case GNU chmod relies on.
 */
#define _GNU_SOURCE

#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

/* The body of gnulib's AC_RUN_IFELSE program, unchanged. 0 means "yes". */
static int gnulib_probe(void)
{
    int permissive = S_IRWXU | S_IRWXG | S_IRWXO;
    int desired = S_IRUSR | S_IWUSR;
    int result = 0;
#define file "conftest.fchmodat"
    struct stat st;
    if (creat (file, permissive) < 0)
        return 1;
    /* Test whether fchmodat rejects a trailing slash on a non-directory.
       This test fails on AIX 7.2.  */
    if (fchmodat (AT_FDCWD, file "/", desired, 0) == 0)
        result |= 2;
    /* Test whether fchmodat+AT_SYMLINK_NOFOLLOW works on non-symlinks.
       This test fails on GNU/Linux with glibc 2.31 (but not on
       GNU/kFreeBSD nor GNU/Hurd) and Cygwin 2.9.  */
    if (fchmodat (AT_FDCWD, file, desired, AT_SYMLINK_NOFOLLOW) != 0)
        result |= 4;
    if (stat (file, &st) != 0)
        return 1;
    if ((st.st_mode & permissive) != desired)
        result |= 4;
    return result;
#undef file
}

int main(void)
{
    const char *dir = "/tmp/fchmodat-gnulib-probe";
    struct stat st;

    if (mkdir(dir, 0755) != 0 && errno != EEXIST) {
        perror("mkdir");
        return 10;
    }
    if (chdir(dir) != 0) {
        perror("chdir");
        return 10;
    }

    int probe = gnulib_probe();
    if (probe != 0) {
        fprintf(stderr, "gnulib fchmodat probe returned %d\n", probe);
        return 11;
    }

    /* POSIX: AT_SYMLINK_NOFOLLOW on a symlink changes the link's mode or
       fails with EOPNOTSUPP. GNU chmod treats EOPNOTSUPP as "not applied".
       Either way the target's mode must not change. */
    if (chmod("conftest.fchmodat", 0640) != 0) {
        perror("chmod target");
        return 12;
    }
    unlink("conftest.link");
    if (symlink("conftest.fchmodat", "conftest.link") != 0) {
        perror("symlink");
        return 12;
    }
    errno = 0;
    int rc = fchmodat(AT_FDCWD, "conftest.link", 0700, AT_SYMLINK_NOFOLLOW);
    if (rc != 0 && errno != EOPNOTSUPP) {
        fprintf(stderr, "fchmodat(symlink, AT_SYMLINK_NOFOLLOW): errno=%d (%s)\n",
            errno, strerror(errno));
        return 13;
    }
    if (stat("conftest.fchmodat", &st) != 0 || (st.st_mode & 07777) != 0640) {
        fprintf(stderr, "symlink target mode changed to %o\n",
            (unsigned) (st.st_mode & 07777));
        return 14;
    }

    unlink("conftest.link");
    unlink("conftest.fchmodat");
    puts("FCHMODAT_GNULIB_PROBE_PASS");
    return 0;
}
