/* Keys that a terminal program types for a person. foot, tmux and script write
 * to the master side what they get, and the terminal makes a signal of Ctrl+C
 * and Ctrl+\ for the foreground job. Prints the same on macOS. */
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/wait.h>
#include <termios.h>
#include <unistd.h>
#ifdef __APPLE__
#include <util.h>
#else
#include <pty.h>
#endif

#define CHECK(condition) do { if (!(condition)) { perror(#condition); exit(1); } } while (0)

static void expect(int master, const char *text) {
    char seen[256] = "";
    size_t length = 0;
    while (!strstr(seen, text)) {
        ssize_t count = read(master, seen + length, sizeof seen - 1 - length);
        CHECK(count > 0);
        seen[length += (size_t)count] = 0;
    }
}

/* A session with a job in the foreground, which waits in read() or not at all. */
static pid_t start(int *master, int reads) {
    int slave;
    CHECK(openpty(master, &slave, NULL, NULL, NULL) == 0);
    pid_t job = fork();
    CHECK(job >= 0);
    if (job == 0) {
        close(*master);
        CHECK(setsid() > 0 && ioctl(slave, TIOCSCTTY, 0) == 0);
        CHECK(write(slave, "ready", 5) == 5);
        char byte;
        while (reads) CHECK(read(slave, &byte, 1) >= 0);
        for (;;) pause();
    }
    close(slave);
    expect(*master, "ready");
    return job;
}

static void type(int master, const char *keys) {
    CHECK(write(master, keys, strlen(keys)) == (ssize_t)strlen(keys));
}

static void ends(int master, pid_t job, const char *keys) {
    int status;
    type(master, keys);
    CHECK(waitpid(job, &status, 0) == job);
    int signal = WIFSIGNALED(status) ? WTERMSIG(status) : 0;
    puts(signal == SIGINT ? "ended by SIGINT" : signal == SIGQUIT ? "ended by SIGQUIT" : "ended otherwise");
    close(master);
}

int main(void) {
    int master;
    for (int reads = 0; reads < 2; reads++) {
        pid_t job = start(&master, reads);
        ends(master, job, "typed\x03");
    }
    pid_t job = start(&master, 1);
    ends(master, job, "\x1c");

    /* A program that takes the keys as they are gets the bytes. */
    struct termios raw;
    int slave;
    char byte = 0;
    CHECK(openpty(&master, &slave, NULL, NULL, NULL) == 0 && tcgetattr(slave, &raw) == 0);
    cfmakeraw(&raw);
    CHECK(tcsetattr(slave, TCSANOW, &raw) == 0);
    type(master, "\x03");
    CHECK(read(slave, &byte, 1) == 1);
    printf("without signals: %d\n", byte);
    puts("PASS");
    return 0;
}
