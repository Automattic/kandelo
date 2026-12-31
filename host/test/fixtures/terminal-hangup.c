/* Who hears that a terminal is gone, or that the leader of its session is.
 * Prints the same on macOS. */
#define _GNU_SOURCE
#define _DARWIN_C_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/wait.h>
#include <termios.h>
#include <unistd.h>

#define CHECK(e) do { if (!(e)) { fprintf(stderr, "FAIL line %d: %s (%s)\n", __LINE__, #e, strerror(errno)); exit(1); } } while (0)

static int news[2]; /* what the programs have to say */
static const char *name;
static pid_t front; /* the foreground job */

static void hung_up(int signal)
{
    (void)signal;
    write(news[1], name, strlen(name));
    write(news[1], " hung up\n", 9);
    _exit(0);
}

/* A job of the session that leads a group of its own. */
static pid_t job(const char *who, void (*on_hangup)(int))
{
    int ready[2];
    char byte;
    CHECK(pipe(ready) == 0);
    pid_t pid = fork();
    if (pid == 0) {
        name = who;
        setpgid(0, 0);
        signal(SIGHUP, on_hangup);
        write(ready[1], "", 1);
        close(ready[0]);
        close(ready[1]);
        alarm(20);
        for (;;) pause();
    }
    CHECK(read(ready[0], &byte, 1) == 1);
    close(ready[0]);
    close(ready[1]);
    setpgid(pid, pid);
    return pid;
}

/* A leader with a job in the foreground and one in the background. */
static void lead(const char *path, int master, void (*then)(int terminal))
{
    close(master);
    close(news[0]);
    CHECK(setsid() > 0);
    int terminal = open(path, O_RDWR);
    CHECK(terminal >= 0 && ioctl(terminal, TIOCSCTTY, 0) == 0);
    signal(SIGTTOU, SIG_IGN);
    front = job("the foreground job", hung_up);
    pid_t back = job("the background job", hung_up);
    CHECK(tcsetpgrp(terminal, front) == 0);
    dprintf(news[1], "ready\n");
    then(terminal);
    kill(back, SIGKILL);
    _exit(0);
}

static volatile sig_atomic_t told;
static void note(int signal) { told = signal; }

static void end(int terminal) { (void)terminal; }

static void wait_for_the_end(int terminal)
{
    sigset_t hangup, before;
    char byte;
    sigemptyset(&hangup);
    sigaddset(&hangup, SIGHUP);
    sigprocmask(SIG_BLOCK, &hangup, &before);
    signal(SIGHUP, note);
    signal(SIGPIPE, SIG_DFL);
    dprintf(news[1], "listening\n");
    while (!told) sigsuspend(&before);
    struct pollfd ask = { terminal, POLLIN, 0 };
    CHECK(poll(&ask, 1, 0) == 1 && (ask.revents & POLLHUP));
    CHECK(read(terminal, &byte, 1) == 0);
    CHECK(write(terminal, "x", 1) == -1 && errno == EIO);
    dprintf(news[1], "the leader hung up: reads end, writes fail\n");
}

static void run(const char *what, void (*then)(int), int close_first)
{
    char text[512] = "", path[128];
    int length = 0, got, master = posix_openpt(O_RDWR | O_NOCTTY);
    CHECK(master >= 0 && grantpt(master) == 0 && unlockpt(master) == 0);
    snprintf(path, sizeof path, "%s", ptsname(master));
    CHECK(pipe(news) == 0);
    printf("%s\n", what);
    fflush(stdout);
    pid_t leader = fork();
    if (leader == 0) lead(path, master, then);
    close(news[1]);
    while ((got = read(news[0], text + length, sizeof text - 1 - length)) > 0) {
        length += got;
        text[length] = 0;
        if (close_first && strstr(text, "listening")) {
            close(master);
            close_first = 0;
        }
    }
    int status;
    CHECK(waitpid(leader, &status, 0) == leader);
    printf("%sleader: %d\n", text, WIFEXITED(status) ? WEXITSTATUS(status) : -WTERMSIG(status));
    close(news[0]);
    if (!strstr(text, "listening")) close(master);
}

static void ignore_it(int terminal)
{
    /* As nohup does. This one is in the foreground when the leader ends. */
    pid_t kept = job("nobody", SIG_IGN);
    CHECK(tcsetpgrp(terminal, kept) == 0);
    kill(front, SIGKILL); /* not in the foreground now, so it would stay */
    pid_t watcher = fork();
    if (watcher == 0) {
        setsid();
        while (getppid() != 1) usleep(1000);
        usleep(100000);
        dprintf(news[1], "who ignores it lives: %d\n", kill(kept, SIGKILL));
        _exit(0);
    }
}

int main(void)
{
    alarm(30);
    run("the leader ends", end, 0);
    run("the terminal goes", wait_for_the_end, 1);
    run("the leader ends, SIGHUP is ignored", ignore_it, 0);
    puts("PASS");
    return 0;
}
