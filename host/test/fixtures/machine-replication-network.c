/*
 * Prints "ready", then reads one line of its standard input. It connects to
 * the service of its host at 192.0.2.1:7031, sends "foo" and reads the
 * answer to its end. It then listens on port 7032 and serves four HTTP
 * requests, one after another: it answers each with the path of the
 * request. The program then prints the answer of the service and the four
 * paths, one on each line. Returns 1 when a call fails.
 * host/test/machine-replication.test.ts answers the recording machine from
 * its host, over the connection, over two connections to the server and
 * with two requests of the kernel's own HTTP client. It runs the copy in a
 * new host with the recorded replication log, no service and no client: the
 * copy must print what the recording machine printed.
 */
#include <arpa/inet.h>
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
#include <unistd.h>

#define SERVICE_PORT 7031
#define PORT 7032
#define REQUESTS 4
#define ROOM 64

static int send_all(int fd, const char *bytes, size_t length)
{
    while (length > 0) {
        ssize_t count = write(fd, bytes, length);
        if (count <= 0) return -1;
        bytes += count;
        length -= (size_t)count;
    }
    return 0;
}

static int ask(char *answer)
{
    struct sockaddr_in service = { .sin_family = AF_INET, .sin_port = htons(SERVICE_PORT) };
    int fd = socket(AF_INET, SOCK_STREAM, 0);
    size_t have = 0;
    ssize_t count = 0;

    if (fd < 0 || inet_pton(AF_INET, "192.0.2.1", &service.sin_addr) != 1) return -1;
    if (connect(fd, (struct sockaddr *)&service, sizeof service) != 0) return -1;
    if (send_all(fd, "foo", 3) != 0 || shutdown(fd, SHUT_WR) != 0) return -1;
    while (have < ROOM - 1 && (count = read(fd, answer + have, ROOM - 1 - have)) > 0) have += (size_t)count;
    answer[have] = 0;
    return count == 0 && close(fd) == 0 ? 0 : -1;
}

static int serve(int listener, char *path)
{
    char request[1024] = "";
    char answer[256];
    size_t have = 0;
    int length;
    int fd = accept(listener, NULL, NULL);

    if (fd < 0) return -1;
    while (strstr(request, "\r\n\r\n") == NULL) {
        ssize_t count = have < sizeof request - 1 ? read(fd, request + have, sizeof request - 1 - have) : 0;
        if (count <= 0) return -1;
        have += (size_t)count;
        request[have] = 0;
    }
    if (sscanf(request, "%*s %63s", path) != 1) return -1;
    length = snprintf(answer, sizeof answer,
        "HTTP/1.1 200 OK\r\nContent-Length: %zu\r\nConnection: close\r\n\r\n%s", strlen(path), path);
    return send_all(fd, answer, (size_t)length) == 0 && close(fd) == 0 ? 0 : -1;
}

int main(void)
{
    char line[64];
    char answer[ROOM];
    char paths[REQUESTS][ROOM];
    struct sockaddr_in address = { .sin_family = AF_INET, .sin_port = htons(PORT) };
    int listener;

    setvbuf(stdout, NULL, _IOLBF, 0);
    printf("ready\n");
    if (read(0, line, sizeof line) <= 0) return 1;
    if (ask(answer) != 0) return 1;
    listener = socket(AF_INET, SOCK_STREAM, 0);
    if (listener < 0 || bind(listener, (struct sockaddr *)&address, sizeof address) != 0) return 1;
    if (listen(listener, REQUESTS) != 0) return 1;
    for (int request = 0; request < REQUESTS; request++) {
        if (serve(listener, paths[request]) != 0) return 1;
    }
    printf("%s\n", answer);
    for (int request = 0; request < REQUESTS; request++) printf("%s\n", paths[request]);
    return 0;
}
