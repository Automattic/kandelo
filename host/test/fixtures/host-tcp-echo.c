// Returns what clients send, until one resets its connection.
#include <errno.h>
#include <netinet/in.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/socket.h>
#include <unistd.h>

int main(int argc, char **argv) {
    struct sockaddr_in address = {.sin_family = AF_INET, .sin_port = htons(atoi(argv[argc - 1]))};
    int listener = socket(AF_INET, SOCK_STREAM, 0);
    if (bind(listener, (void *)&address, sizeof address) || listen(listener, 4)) {
        perror("listen");
        return 1;
    }
    for (;;) {
        int fd = accept(listener, NULL, NULL);
        char data[16384];
        ssize_t count;
        while ((count = read(fd, data, sizeof data)) > 0) {
            for (ssize_t sent = 0; sent < count;) {
                ssize_t more = write(fd, data + sent, count - sent);
                if (more < 0) return 2;
                sent += more;
            }
        }
        if (count < 0) return errno == ECONNRESET ? 0 : 3;
        close(fd);
    }
}
