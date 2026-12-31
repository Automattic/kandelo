/* Nobody has the other end of the host's named pipe in the directory argv[1].
 * Opening it must fail, not wait: the host would wait with every program.
 * What needs no open works. Runs on Node and Wasmtime.
 * WHY C: the calls are those of a C program. */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

#define CHECK(condition) \
    do { if (!(condition)) { printf("line %d: %s\n", __LINE__, strerror(errno)); return 1; } } while (0)

static int refuses(const char *name, mode_t kind)
{
    static const int flags[] = {
        O_RDONLY, O_WRONLY, O_RDWR, O_RDONLY | O_NONBLOCK, O_WRONLY | O_CREAT | O_TRUNC, O_PATH,
    };
    struct stat about;
    CHECK(stat(name, &about) == 0 && (about.st_mode & S_IFMT) == kind);
    for (size_t i = 0; i < sizeof flags / sizeof *flags; i++)
        CHECK(open(name, flags[i], 0600) == -1 && errno == ENXIO);
    CHECK(chmod(name, 0700) == 0);
    CHECK(execl(name, name, (char *)0) == -1 && errno == EACCES);
    return 0;
}

/* Whether a record of the kernel log has `text`. */
static int logged(const char *text)
{
    char record[2048];
    ssize_t length;
    int fd = open("/dev/kmsg", O_RDONLY | O_NONBLOCK), found = 0;
    while (!found && (length = read(fd, record, sizeof record - 1)) > 0) {
        record[length] = 0;
        found = strstr(record, text) != 0;
    }
    close(fd);
    return found;
}

int main(int argc, char **argv)
{
    CHECK(argc == 2 && chdir(argv[1]) == 0);
    CHECK(symlink("pipe", "link") == 0);
    if (refuses("pipe", S_IFIFO) || refuses("link", S_IFIFO))
        return 1;
    if (access("socket", F_OK) == 0 && refuses("socket", S_IFSOCK))
        return 1;
    CHECK(logged("/pipe is a named pipe of the host"));
    CHECK(rename("pipe", "moved") == 0 && unlink("moved") == 0 && unlink("link") == 0);
    puts("refused");
    return 0;
}
