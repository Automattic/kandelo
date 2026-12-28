/* Listen on ADDRESS PORT, and accept connections until one sends 'q'. */
#include <arpa/inet.h>
#include <netinet/in.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <unistd.h>

int main(int argc, char **argv)
{
    struct sockaddr_in6 v6 = {.sin6_family = AF_INET6, .sin6_port = htons(atoi(argv[2]))};
    struct sockaddr_in v4 = {.sin_family = AF_INET, .sin_port = htons(atoi(argv[2]))};
    int is_v6 = !!strchr(argv[1], ':');
    if (inet_pton(is_v6 ? AF_INET6 : AF_INET, argv[1],
                  is_v6 ? (void *)&v6.sin6_addr : (void *)&v4.sin_addr) != 1) return 1;
    int listener = socket(is_v6 ? AF_INET6 : AF_INET, SOCK_STREAM, 0);
    if (is_v6 ? bind(listener, (struct sockaddr *)&v6, sizeof v6)
              : bind(listener, (struct sockaddr *)&v4, sizeof v4)) return 2;
    if (listen(listener, 4)) return 3;
    for (char byte = 0; byte != 'q';) {
        int fd = accept(listener, 0, 0);
        if (fd < 0) return 4;
        if (read(fd, &byte, 1) == 1) write(fd, &byte, 1);
        close(fd);
    }
    return 0;
}
