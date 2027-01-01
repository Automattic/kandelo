/* A connection to a peer outside the computer, with SO_LINGER and no time to
 * linger, ends while a call waits on it.
 *
 * held ADDRESS PORT: another thread closes it; the waiting call keeps it open
 * until its time is up. killed ADDRESS PORT: the process that waits is killed.
 * writing PORT: a client that this program writes to resets it. */
#include <arpa/inet.h>
#include <errno.h>
#include <pthread.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/time.h>
#include <sys/wait.h>
#include <unistd.h>

#define CHECK(ok) do { if (!(ok)) { printf("%s: %s\n", #ok, strerror(errno)); return 1; } } while (0)

static void *receive(void *argument) {
    char byte;
    return (void *)(long)(recv(*(int *)argument, &byte, 1, 0) == -1 ? errno : 0);
}

int main(int argc, char **argv) {
    struct linger at_once = { 1, 0 };
    struct timeval limit = { 0, 200000 };
    struct sockaddr_in address = { .sin_family = AF_INET, .sin_port = htons(atoi(argv[argc - 1])) };
    int fd = socket(AF_INET, SOCK_STREAM, 0), status;
    if (!strcmp(argv[1], "writing")) {
        static char data[65536];
        ssize_t count;
        CHECK(bind(fd, (struct sockaddr *)&address, sizeof address) == 0 && listen(fd, 1) == 0);
        int client = accept(fd, NULL, NULL);
        CHECK(client >= 0);
        signal(SIGPIPE, SIG_IGN);
        while ((count = write(client, data, sizeof data)) > 0) {}
        printf("write: %s\n", strerror(errno));
        return 0;
    }
    inet_pton(AF_INET, argv[2], &address.sin_addr);
    CHECK(setsockopt(fd, SOL_SOCKET, SO_LINGER, &at_once, sizeof at_once) == 0);
    CHECK(connect(fd, (struct sockaddr *)&address, sizeof address) == 0);
    if (!strcmp(argv[1], "held")) {
        pthread_t thread;
        void *error;
        int waiting = fd;
        CHECK(setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &limit, sizeof limit) == 0);
        CHECK(pthread_create(&thread, NULL, receive, &waiting) == 0);
        usleep(50000);
        CHECK(close(fd) == 0);
        CHECK(pthread_join(thread, &error) == 0);
        printf("recv: %s\n", strerror((long)error));
    } else {
        pid_t child = fork();
        CHECK(child >= 0);
        if (child == 0) receive(&fd);
        close(fd);
        usleep(100000);
        CHECK(kill(child, SIGKILL) == 0 && waitpid(child, &status, 0) == child);
        printf("killed: %d\n", WTERMSIG(status));
    }
    fflush(stdout);
    /* It has been reset by now, not by the end of this program. */
    sleep(1);
    return 0;
}
