/*
 * What execve and execveat do with their arguments: every refusal has its
 * errno and leaves the caller running, and what is accepted reaches the new
 * program byte for byte. The program execs itself, through a directory, a
 * descriptor, a plain path and a script in turn.
 */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/syscall.h>
#include <unistd.h>

extern char **environ;

/* musl has no wrapper for it. */
static int execveat(int fd, const char *path, char *const argv[], char *const envp[], int flags)
{
    return syscall(SYS_execveat, fd, path, argv, envp, flags);
}

static int failures;
static char long_argument[5001];
static char odd_argument[] = "\xdf\xff h\xc3\xa9";

static void refused(const char *what, int result, int expected)
{
    if (result != -1 || errno != expected) {
        printf("%s: result %d, %s\n", what, result, strerror(errno));
        failures++;
    }
}

static void check_refusals(void)
{
    static char path[PATH_MAX + 1];
    /* Together, arguments and environment may take 4 MiB. */
    static char huge[4 * 1024 * 1024 + 1];
    static char one_of_many[1024];
    static char *many[4 * 1024 + 1];
    char *none[] = { NULL };
    /* Volatile, so that the compiler does not reason about a bad pointer. */
    char *volatile bad = (char *)0xfffffff0u;
    char *bad_entry[] = { "x", bad, NULL };
    char *huge_entry[] = { huge, NULL };
    int file = open("/bin/probe", O_RDONLY);

    memset(path, 'a', PATH_MAX);
    memset(huge, 'b', sizeof(huge) - 1);
    memset(one_of_many, 'c', sizeof(one_of_many) - 1);
    for (int i = 0; i < 4 * 1024; i++)
        many[i] = one_of_many;

    refused("null path", execve((char *)NULL, none, none), EFAULT);
    refused("bad path", execve(bad, none, none), EFAULT);
    refused("empty path", execve("", none, none), ENOENT);
    refused("long path", execve(path, none, none), ENAMETOOLONG);
    refused("missing", execve("/bin/missing", none, none), ENOENT);
    refused("bad argv", execve("/bin/probe", (char **)bad, none), EFAULT);
    refused("bad argument", execve("/bin/probe", bad_entry, none), EFAULT);
    refused("bad environment", execve("/bin/probe", none, bad_entry), EFAULT);
    refused("huge argument", execve("/bin/probe", huge_entry, none), E2BIG);
    refused("many arguments", execve("/bin/probe", many, none), E2BIG);
    refused("not a directory", execveat(file, "probe", none, none, 0), ENOTDIR);
    refused("closed descriptor", execveat(99, "probe", none, none, 0), EBADF);
    refused("empty path at", execveat(file, "", none, none, 0), ENOENT);
    close(file);
}

static int same_arguments(char **argv)
{
    return argv[2] && !strcmp(argv[2], long_argument) && argv[3] && !*argv[3]
        && argv[4] && !strcmp(argv[4], odd_argument) && !argv[5]
        && environ[0] && !strcmp(environ[0], "ONLY=1") && !environ[1];
}

static int write_script(void)
{
    static const char text[] = "#!/bin/probe from a script\n";
    int fd = open("script", O_WRONLY | O_CREAT | O_TRUNC, 0755);

    return fd >= 0 && write(fd, text, sizeof(text) - 1) == sizeof(text) - 1 && close(fd) == 0;
}

int main(int argc, char **argv)
{
    memset(long_argument, 'x', sizeof(long_argument) - 1);
    char *next[] = { "probe", NULL, long_argument, "", odd_argument, NULL };
    char *environment[] = { "ONLY=1", NULL };
    const char *step = argc > 1 ? argv[1] : "start";

    if (!strcmp(step, "from a script")) {
        /* The interpreter's name and argument come first, then the script's
         * name as it was given, then the caller's other arguments. */
        if (strcmp(argv[0], "/bin/probe") || argc < 3 || strcmp(argv[2], "./script")) {
            printf("%s: wrong names\n", step);
            return 1;
        }
        argv++;
    }
    if (strcmp(step, "start") && !same_arguments(argv)) {
        printf("%s: wrong arguments\n", step);
        return 1;
    }
    if (!strcmp(step, "start")) {
        check_refusals();
        puts(failures ? "refusals wrong" : "refusals ok");
        fflush(stdout);
        next[1] = "from a directory";
        execveat(open("/bin", O_RDONLY | O_DIRECTORY), "./probe", next, environment, 0);
    } else if (!strcmp(step, "from a directory")) {
        puts(step);
        fflush(stdout);
        next[1] = "from a descriptor";
        execveat(open("/bin/probe", O_RDONLY), "", next, environment, AT_EMPTY_PATH);
    } else if (!strcmp(step, "from a descriptor")) {
        puts(step);
        fflush(stdout);
        next[1] = "from here";
        if (chdir("/bin") == 0)
            execve("probe", next, environment);
    } else if (!strcmp(step, "from here")) {
        puts(step);
        fflush(stdout);
        next[1] = "script";
        if (write_script())
            execve("./script", next + 1, environment);
    } else {
        puts(step);
        return 0;
    }
    printf("%s: %s\n", step, strerror(errno));
    return 1;
}
