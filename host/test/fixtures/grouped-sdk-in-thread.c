/* WHY C: the probe exercises these calls the way C programs make them,
 * through musl and the grouped SDK's translation, in a grouped process.
 *
 * Calls the in-thread kernel runs (getpid, pipe read and write, /tmp
 * locks), a caught SIGPIPE that must reach its handler before write
 * returns, and a blocking read that must wait and a nanosleep, which a
 * grouped thread leaves to the channel. The test checks which calls ran in-thread. */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <signal.h>
#include <stdio.h>
#include <string.h>
#include <sys/file.h>
#include <time.h>
#include <unistd.h>
#define CHECK(e) do { if (!(e)) { fprintf(stderr, "FAIL %d errno=%d: %s\n", __LINE__, errno, #e); _exit(1); } } while (0)
static volatile sig_atomic_t piped;
static void on_pipe(int sig) { (void)sig; piped = 1; }
static int late[2];
static void *write_late(void *arg) {
    (void)arg;
    struct timespec pause = { 0, 20 * 1000 * 1000 };
    nanosleep(&pause, NULL);
    CHECK(write(late[1], "z", 1) == 1);
    return NULL;
}
int main(void) {
    pid_t self = getpid();
    for (int i = 0; i < 1000; i++) CHECK(getpid() == self);
    int fds[2];
    CHECK(pipe(fds) == 0);
    char out[100], in[100];
    memset(out, 'x', sizeof out);
    for (int i = 0; i < 100; i++) {
        CHECK(write(fds[1], out, sizeof out) == (ssize_t)sizeof out);
        CHECK(read(fds[0], in, sizeof in) == (ssize_t)sizeof in);
    }
    CHECK(memcmp(in, out, sizeof in) == 0);
    int file = open("/tmp/grouped-in-thread-lock", O_RDWR | O_CREAT | O_TRUNC, 0600);
    CHECK(file >= 0);
    struct flock lock = { .l_type = F_WRLCK, .l_whence = SEEK_SET, .l_start = 0, .l_len = 1 };
    for (int i = 0; i < 50; i++) {
        lock.l_type = F_WRLCK;
        CHECK(fcntl(file, F_OFD_SETLK, &lock) == 0);
        lock.l_type = F_UNLCK;
        CHECK(fcntl(file, F_OFD_SETLK, &lock) == 0);
        CHECK(flock(file, LOCK_EX | LOCK_NB) == 0);
        CHECK(flock(file, LOCK_UN) == 0);
    }
    /* A caught SIGPIPE from a write to a pipe with no reader runs its
     * handler before write returns EPIPE, as for any write. */
    CHECK(signal(SIGPIPE, on_pipe) != SIG_ERR);
    CHECK(close(fds[0]) == 0);
    CHECK(write(fds[1], "y", 1) == -1 && errno == EPIPE);
    CHECK(piped == 1);
    CHECK(close(fds[1]) == 0);
    /* A blocking read that has to wait. */
    CHECK(pipe(late) == 0);
    pthread_t writer;
    CHECK(pthread_create(&writer, NULL, write_late, NULL) == 0);
    char byte = 0;
    CHECK(read(late[0], &byte, 1) == 1 && byte == 'z');
    CHECK(pthread_join(writer, NULL) == 0);
    CHECK(close(file) == 0 && unlink("/tmp/grouped-in-thread-lock") == 0);
    printf("grouped-sdk-in-thread PASS\n");
    return 0;
}
