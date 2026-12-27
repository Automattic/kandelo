// The engine has no Worker for the first child: fork fails and leaves no
// process. The next one runs.
#include <errno.h>
#include <stdio.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

#define CHECK(what) do { if (!(what)) { \
    fprintf(stderr, "%s: %s\n", #what, strerror(errno)); return 1; } } while (0)

int main(void) {
    int status;
    errno = 0;
    CHECK(fork() == -1 && errno == EAGAIN);
    CHECK(waitpid(-1, &status, 0) == -1 && errno == ECHILD);
    pid_t child = fork();
    CHECK(child >= 0);
    if (child == 0) _exit(7);
    CHECK(waitpid(child, &status, 0) == child && WIFEXITED(status) && WEXITSTATUS(status) == 7);
    puts("grouped-sdk-fork-refused PASS");
    return 0;
}
