#include <fcntl.h>
#include <setjmp.h>
#include <signal.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>

int main(int argc, char **argv)
{
    if (argc == 1 && !strcmp(argv[0], "terminate-guest")) {
        raise(SIGTERM);
        return 8;
    }
    if (argc == 2 && !strcmp(argv[0], "build-guest")) {
        const char *environment = getenv("KANDELO_BUILD_TEST");
        if (strcmp(argv[1], "arg with spaces") || !environment || strcmp(environment, "guest environment"))
            return 4;
        jmp_buf jump;
        int jumped = setjmp(jump);
        if (jumped == 0)
            longjmp(jump, 13);
        if (jumped != 13)
            return 6;
        if (write(STDOUT_FILENO, argv[1], strlen(argv[1])) != (ssize_t)strlen(argv[1]) ||
            write(STDERR_FILENO, environment, strlen(environment)) != (ssize_t)strlen(environment))
            return 5;
        return 7;
    }
    char buffer[8];
    int fd = open("/probe", O_RDONLY);
    if (fd < 0)
        return 1;
    struct stat metadata;
    /* The runner's image packs /probe into one 4 KiB direct block. */
    if (fstat(fd, &metadata) != 0 || metadata.st_blksize <= 0 ||
        metadata.st_blocks != 4096 / 512)
        return 9;
    if (read(fd, buffer, sizeof buffer) != sizeof buffer ||
        memcmp(buffer, "kandelo\n", sizeof buffer) != 0 || close(fd) != 0)
        return 2;

    const struct timespec delay = { .tv_nsec = 10000000 };
    if (nanosleep(&delay, 0) != 0)
        return 3;
    return 0;
}
