/* Two programs exchange UDP datagrams over the loopback interface.
 *
 * usage: udp-between-processes 4|6 write|send
 *
 * The parent starts the child before it opens its socket, so neither process
 * holds a copy of the other's: every datagram has to cross between them. */
#include <arpa/inet.h>
#include <netinet/in.h>
#include <poll.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/wait.h>
#include <unistd.h>

#define CHECK(ok) do { if (!(ok)) { perror(#ok); exit(1); } } while (0)

static int six;

static socklen_t loopback(struct sockaddr_storage *storage, in_port_t port) {
    memset(storage, 0, sizeof *storage);
    if (six) {
        struct sockaddr_in6 *address = (struct sockaddr_in6 *)storage;
        address->sin6_family = AF_INET6;
        address->sin6_addr = in6addr_loopback;
        address->sin6_port = port;
        return sizeof *address;
    }
    struct sockaddr_in *address = (struct sockaddr_in *)storage;
    address->sin_family = AF_INET;
    address->sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    address->sin_port = port;
    return sizeof *address;
}

static void wait_readable(int fd, const char *who) {
    struct pollfd ready = { .fd = fd, .events = POLLIN };
    int count = poll(&ready, 1, 10000);
    if (count == 0) { fprintf(stderr, "%s: no datagram\n", who); exit(1); }
    CHECK(count == 1);
}

static void client(int ready, int use_write) {
    in_port_t port;
    struct sockaddr_storage server;
    char reply[16] = "";
    CHECK(read(ready, &port, sizeof port) == sizeof port);
    int fd = socket(six ? AF_INET6 : AF_INET, SOCK_DGRAM, 0);
    CHECK(fd >= 0);
    CHECK(connect(fd, (struct sockaddr *)&server, loopback(&server, port)) == 0);
    CHECK((use_write ? write(fd, "hello", 5) : send(fd, "hello", 5, 0)) == 5);
    wait_readable(fd, "client");
    CHECK(read(fd, reply, sizeof reply) == 5);
    printf("client: %s\n", reply);
    fflush(stdout);
    _exit(0);
}

int main(int argc, char **argv) {
    int ready[2], status;
    struct sockaddr_storage address;
    char request[16] = "";
    CHECK(argc == 3);
    six = argv[1][0] == '6';
    CHECK(pipe(ready) == 0);
    pid_t child = fork();
    CHECK(child >= 0);
    if (child == 0) client(ready[0], strcmp(argv[2], "write") == 0);

    int fd = socket(six ? AF_INET6 : AF_INET, SOCK_DGRAM, 0);
    CHECK(fd >= 0);
    CHECK(bind(fd, (struct sockaddr *)&address, loopback(&address, 0)) == 0);
    socklen_t length = sizeof address;
    CHECK(getsockname(fd, (struct sockaddr *)&address, &length) == 0);
    in_port_t port = six ? ((struct sockaddr_in6 *)&address)->sin6_port
                         : ((struct sockaddr_in *)&address)->sin_port;
    CHECK(write(ready[1], &port, sizeof port) == sizeof port);

    wait_readable(fd, "server");
    length = sizeof address;
    CHECK(recvfrom(fd, request, sizeof request, 0, (struct sockaddr *)&address, &length) == 5);
    printf("server: %s\n", request);
    fflush(stdout);
    CHECK(sendto(fd, "world", 5, 0, (struct sockaddr *)&address, length) == 5);
    CHECK(waitpid(child, &status, 0) == child);
    return WIFEXITED(status) ? WEXITSTATUS(status) : 1;
}
