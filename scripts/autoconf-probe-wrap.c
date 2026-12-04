/*
 * Guest helper for scripts/autoconf-probe-server.ts (xtask autoconf-probes).
 *
 * Usage: autoconf-probe-wrap DIR MANIFEST ARGV0 [ARGS...]
 *
 * Creates DIR, recreates configure's fixtures in it from MANIFEST, and execs
 * ./conftest with ARGV0 and ARGS. Autoconf runs a test program in its build
 * directory beside files, symlinks and hard links it made for that test (and
 * confdefs.h, which some programs read), so the probe needs them in place.
 * Manifest lines are tab-separated:
 *   d NAME MODE         directory
 *   f NAME MODE BLOB    regular file, copied from BLOB (written by the host)
 *   l NAME TARGET       symbolic link
 *   h NAME OLD          hard link to an earlier entry
 * Files are copied rather than renamed so they belong to the probe's user.
 */
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>
static int copy(const char *from, const char *to, mode_t mode)
{
    int in = open(from, O_RDONLY), out = open(to, O_WRONLY | O_CREAT | O_TRUNC, mode);
    if (in < 0 || out < 0) return -1;
    char buf[65536]; ssize_t n;
    while ((n = read(in, buf, sizeof buf)) > 0)
        if (write(out, buf, n) != n) return -1;
    close(in); close(out);
    return chmod(to, mode);
}
int main(int argc, char **argv)
{
    if (argc < 4) return 120;
    if (mkdir(argv[1], 0755) != 0) { perror("autoconf-probe-wrap mkdir"); return 121; }
    FILE *m = fopen(argv[2], "r");
    if (!m || chdir(argv[1]) != 0) { perror("autoconf-probe-wrap setup"); return 122; }
    char line[8192];
    while (fgets(line, sizeof line, m)) {
        line[strcspn(line, "\n")] = 0;
        char *kind = strtok(line, "\t"), *name = strtok(NULL, "\t"), *a = strtok(NULL, "\t"), *b = strtok(NULL, "\t");
        int rc = 0;
        if (!kind || !name) continue;
        if (*kind == 'd') rc = mkdir(name, strtol(a, 0, 8));
        else if (*kind == 'f') rc = copy(b, name, strtol(a, 0, 8));
        else if (*kind == 'l') rc = symlink(a, name);
        else if (*kind == 'h') rc = link(a, name);
        if (rc != 0) { fprintf(stderr, "autoconf-probe-wrap %s %s: %s\n", kind, name, strerror(errno)); return 124; }
    }
    execv("./conftest", argv + 3);
    perror("autoconf-probe-wrap execv");
    return 123;
}
