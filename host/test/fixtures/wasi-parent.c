/* Give a WASI program what it cannot make itself, and become it.
 * Usage: wasi-parent PROGRAM (see wasi-calls.c). */
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <unistd.h>

static void check(const char *what, int result)
{
    if (result >= 0) return;
    printf("%s: %s\n", what, strerror(errno));
    exit(1);
}

int main(int argc, char **argv)
{
    int pair[2], ends[2];
    struct sockaddr_un name = { .sun_family = AF_UNIX, .sun_path = "/tmp/wasi-parent" };

    int terminal = posix_openpt(O_RDWR | O_NOCTTY);
    check("posix_openpt", terminal);
    check("dup2", dup2(terminal, 0));
    /* The program finds `/` at the first free descriptor, which must be 3. */
    for (int fd = 3; fd < 32; fd++) close(fd);
    check("hold 3", open("/dev/null", O_RDONLY));
    check("socketpair", socketpair(AF_UNIX, SOCK_STREAM, 0, pair));
    check("socket", socket(AF_UNIX, SOCK_DGRAM, 0));
    int server = socket(AF_UNIX, SOCK_STREAM, 0);
    check("bind", bind(server, (struct sockaddr *)&name, sizeof name));
    check("listen", listen(server, 1));
    check("pipe", pipe(ends));
    int client = socket(AF_UNIX, SOCK_STREAM, 0);
    check("connect", connect(client, (struct sockaddr *)&name, sizeof name));
    if (pair[0] != 4 || server != 7 || ends[1] != 9) {
        printf("descriptors are %d, %d and %d\n", pair[0], server, ends[1]);
        return 1;
    }
    close(3);
    char *args[] = { "wasi-calls", "inherited", NULL };
    char *env[] = { "WASI=calls", NULL };
    execve(argv[argc - 1], args, env);
    check("execve", -1);
    return 1;
}
