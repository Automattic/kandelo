/*
 * A connection to the outside takes time. A blocking connect waits for it, for
 * no longer than the socket allows, and a caught signal ends the wait but not
 * the connection.
 */
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/time.h>
#include <unistd.h>

/* What the test's network does with a connection to these ports. */
enum { ANSWERS = 1, REFUSES = 2, SILENT = 3 };

#define CHECK(condition) do { if (!(condition)) { \
    printf("FAIL line %d: %s (errno %d)\n", __LINE__, #condition, errno); return 1; } } while (0)

static int try(int fd, int port) {
    struct sockaddr_in address = { .sin_family = AF_INET, .sin_port = htons(port) };
    inet_pton(AF_INET, "192.0.2.1", &address.sin_addr);
    return connect(fd, (struct sockaddr *)&address, sizeof address);
}

static volatile sig_atomic_t rang;
static void on_alarm(int number) { (void)number; rang = 1; }

int main(void) {
    int fd = socket(AF_INET, SOCK_STREAM, 0);
    CHECK(fd >= 0 && try(fd, ANSWERS) == 0);
    CHECK(try(fd, ANSWERS) == -1 && errno == EISCONN);
    close(fd);

    fd = socket(AF_INET, SOCK_STREAM, 0);
    CHECK(try(fd, REFUSES) == -1 && errno == ECONNREFUSED);
    close(fd);

    struct timeval limit = { 0, 80000 };
    fd = socket(AF_INET, SOCK_STREAM, 0);
    CHECK(setsockopt(fd, SOL_SOCKET, SO_SNDTIMEO, &limit, sizeof limit) == 0);
    CHECK(try(fd, SILENT) == -1 && errno == EINPROGRESS);
    close(fd);

    /* SA_RESTART does not make it wait again. */
    struct sigaction action = { .sa_handler = on_alarm, .sa_flags = SA_RESTART };
    struct itimerval timer = { .it_value = { 0, 50000 } };
    fd = socket(AF_INET, SOCK_STREAM, 0);
    CHECK(sigaction(SIGALRM, &action, NULL) == 0 && setitimer(ITIMER_REAL, &timer, NULL) == 0);
    CHECK(try(fd, SILENT) == -1 && errno == EINTR && rang);
    close(fd);

    fd = socket(AF_INET, SOCK_STREAM | SOCK_NONBLOCK, 0);
    CHECK(try(fd, SILENT) == -1 && errno == EINPROGRESS);
    CHECK(try(fd, SILENT) == -1 && errno == EALREADY);
    close(fd);
    puts("PASS");
    return 0;
}
