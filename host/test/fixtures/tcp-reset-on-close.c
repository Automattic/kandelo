/* Close one TCP connection to a peer outside the computer with SO_LINGER set
 * to `seconds`: `connect ADDRESS PORT SECONDS`, or `listen PORT SECONDS`,
 * where the accepted socket takes the option from its listener. `peer PORT`
 * is the other end: it sends one byte and reads until the connection ends. */
#include <arpa/inet.h>
#include <errno.h>
#include <netinet/in.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <unistd.h>

static int fail(const char *call)
{
    printf("%s: %s\n", call, strerror(errno));
    return 1;
}

int main(int argc, char **argv)
{
    int listening = !strcmp(argv[1], "listen");
    struct sockaddr_in address = {.sin_family = AF_INET, .sin_port = htons(atoi(argv[argc - 2]))};
    struct linger linger = {.l_onoff = 1, .l_linger = atoi(argv[argc - 1])};
    int fd = socket(AF_INET, SOCK_STREAM, 0);
    char byte = 'x';
    if (!strcmp(argv[1], "peer")) {
        address.sin_port = htons(atoi(argv[2]));
        if (bind(fd, (struct sockaddr *)&address, sizeof address)) return fail("bind");
        if (listen(fd, 1)) return fail("listen");
        if ((fd = accept(fd, 0, 0)) < 0) return fail("accept");
        if (write(fd, &byte, 1) != 1) return fail("write");
        if (read(fd, &byte, 1) < 0) return fail("read");
        puts("end");
        return 0;
    }
    if (setsockopt(fd, SOL_SOCKET, SO_LINGER, &linger, sizeof linger)) return fail("setsockopt");
    if (listening) {
        int listener = fd;
        if (bind(listener, (struct sockaddr *)&address, sizeof address)) return fail("bind");
        if (listen(listener, 1)) return fail("listen");
        if ((fd = accept(listener, 0, 0)) < 0) return fail("accept");
    } else {
        inet_pton(AF_INET, argv[2], &address.sin_addr);
        if (connect(fd, (struct sockaddr *)&address, sizeof address)) return fail("connect");
    }
    if (read(fd, &byte, 1) != 1) return fail("read");
    if (close(fd)) return fail("close");
    puts("closed");
}
