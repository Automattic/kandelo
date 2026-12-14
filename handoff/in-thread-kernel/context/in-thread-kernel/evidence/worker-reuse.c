/* Sequential fork children; each must see its own pid through direct
 * getpid and send it back through a kernel pipe. Run on Node, where an
 * exited child's idle Worker goes back to the spare pool and the next
 * fork takes it. */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>

int main(int argc, char **argv) {
    int rounds = argc > 1 ? atoi(argv[1]) : 8;
    int bad = 0;
    struct stat st;
    for (int r = 0; r < rounds; r++) {
        int fds[2];
        if (pipe(fds)) { perror("pipe"); return 2; }
        pid_t c = fork();
        if (c < 0) { perror("fork"); return 2; }
        if (c == 0) {
            close(fds[0]);
            pid_t first = getpid();
            for (int i = 0; i < 2000; i++) {
                if (getpid() != first) _exit(3);
                if (stat("/tmp", &st)) _exit(4);
            }
            if (write(fds[1], &first, sizeof first) != sizeof first) _exit(5);
            _exit(0);
        }
        close(fds[1]);
        pid_t seen = -1;
        ssize_t n = read(fds[0], &seen, sizeof seen);
        close(fds[0]);
        int status;
        if (waitpid(c, &status, 0) != c) { perror("waitpid"); return 2; }
        int ok = n == sizeof seen && seen == c && WIFEXITED(status) && WEXITSTATUS(status) == 0;
        printf("round %d child %d saw %d status %d %s\n", r, c, seen,
               WIFEXITED(status) ? WEXITSTATUS(status) : -1, ok ? "ok" : "BAD");
        if (!ok) bad++;
    }
    printf("DONE bad=%d\n", bad);
    return bad != 0;
}
