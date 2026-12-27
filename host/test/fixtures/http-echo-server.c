/* Serves requests one after another until one is for /quit.
 *
 * /echo   answers with the request's body, in chunks
 * /count  answers with the number of requests so far
 * /size/N answers with N bytes that end with the connection
 * /mute   hangs up without an answer, the first time only
 */
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <strings.h>
#include <sys/socket.h>
#include <unistd.h>

static char buffer[65536];

static int send_all(int fd, const char *bytes, size_t length) {
    while (length > 0) {
        ssize_t count = write(fd, bytes, length);
        if (count <= 0) return -1;
        bytes += count;
        length -= (size_t)count;
    }
    return 0;
}

static void echo(int fd, const char *early, size_t early_length, long left) {
    const char *head = "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nVary: a\r\nVary: b\r\n\r\n";
    if (send_all(fd, head, strlen(head)) < 0) return;
    size_t have = early_length;
    memmove(buffer, early, have);
    while (left > 0) {
        if (have == 0) {
            ssize_t count = read(fd, buffer, sizeof buffer);
            if (count <= 0) return;
            have = (size_t)count;
        }
        char size[16];
        int length = snprintf(size, sizeof size, "%zx\r\n", have);
        if (send_all(fd, size, (size_t)length) < 0 || send_all(fd, buffer, have) < 0 ||
            send_all(fd, "\r\n", 2) < 0) return;
        left -= (long)have;
        have = 0;
    }
    send_all(fd, "0\r\n\r\n", 5);
}

int main(int argc, char **argv) {
    int listener = socket(AF_INET, SOCK_STREAM, 0);
    struct sockaddr_in address = { .sin_family = AF_INET, .sin_port = htons(atoi(argv[argc - 1])) };
    if (bind(listener, (struct sockaddr *)&address, sizeof address) < 0 || listen(listener, 128) < 0) {
        perror("listen");
        return 1;
    }
    puts("listening");
    fflush(stdout);
    int muted = 0;
    for (int served = 1;; served++) {
        int fd = accept(listener, NULL, NULL);
        if (fd < 0) { perror("accept"); return 1; }
        size_t have = 0;
        char *end = NULL;
        while (end == NULL && have < sizeof buffer - 1) {
            ssize_t count = read(fd, buffer + have, sizeof buffer - 1 - have);
            if (count <= 0) break;
            have += (size_t)count;
            buffer[have] = 0;
            end = strstr(buffer, "\r\n\r\n");
        }
        if (end == NULL) { close(fd); continue; }
        end += 4;
        char path[64] = "";
        sscanf(buffer, "%*s %63s", path);
        const char *field = strcasestr(buffer, "\r\ncontent-length:");
        long body = field != NULL && field < end ? atol(field + 17) : 0;
        char head[256];
        if (strcmp(path, "/mute") == 0 && !muted) {
            muted = 1;
        } else if (strcmp(path, "/echo") == 0) {
            echo(fd, end, have - (size_t)(end - buffer), body);
        } else if (strncmp(path, "/size/", 6) == 0) {
            long left = atol(path + 6);
            const char *start = "HTTP/1.0 200 OK\r\n\r\n";
            send_all(fd, start, strlen(start));
            memset(buffer, 's', sizeof buffer);
            while (left > 0) {
                size_t length = left < (long)sizeof buffer ? (size_t)left : sizeof buffer;
                if (send_all(fd, buffer, length) < 0) break;
                left -= (long)length;
            }
        } else {
            char count[16];
            int digits = snprintf(count, sizeof count, "%d", served);
            int length = snprintf(head, sizeof head,
                "HTTP/1.1 200 OK\r\nContent-Length: %d\r\n\r\n%s", digits, count);
            send_all(fd, head, (size_t)length);
        }
        int quit = strcmp(path, "/quit") == 0;
        close(fd);
        if (quit) return 0;
    }
}
