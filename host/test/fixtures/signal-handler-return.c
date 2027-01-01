/*
 * What a caught handler's return does to the thread it interrupted, built
 * for both pointer widths by host/test/signal-handler-return.test.ts.
 *
 * The kernel decides both halves of the return (kandelo.syscall-submit.v2,
 * docs/program-extensions.md): it restores the mask the thread had before
 * delivery, whatever the handler did to it, and it resumes a blocked call
 * interrupted by an SA_RESTART handler instead of failing it with EINTR.
 *
 * The handler of an SA_RESETHAND action is gone when it starts.
 *
 * Each other check blocks in read() on an empty pipe and lets an interval timer
 * interrupt it. Only the handler can end the restarted read: it writes the
 * byte the read is waiting for.
 */
#include <errno.h>
#include <signal.h>
#include <stdio.h>
#include <string.h>
#include <sys/time.h>
#include <unistd.h>

static int fds[2];
static volatile sig_atomic_t ran;
static volatile sig_atomic_t mask_inside;

static void arm_timer(void)
{
    struct itimerval timer;
    memset(&timer, 0, sizeof(timer));
    timer.it_value.tv_usec = 100000;
    if (setitimer(ITIMER_REAL, &timer, NULL) != 0) {
        printf("FAIL: setitimer errno=%d\n", errno);
        _exit(1);
    }
}

static void install(void (*handler)(int), int flags, int masked)
{
    struct sigaction sa;
    memset(&sa, 0, sizeof(sa));
    sa.sa_handler = handler;
    sa.sa_flags = flags;
    sigemptyset(&sa.sa_mask);
    if (masked)
        sigaddset(&sa.sa_mask, masked);
    if (sigaction(SIGALRM, &sa, NULL) != 0) {
        printf("FAIL: sigaction errno=%d\n", errno);
        _exit(1);
    }
}

static void feed_reader(int signum)
{
    (void)signum;
    char byte = 'x';
    ran = 1;
    if (write(fds[1], &byte, 1) != 1)
        _exit(2);
}

static void note_only(int signum)
{
    (void)signum;
    ran = 1;
}

/* Records the delivered mask, then blocks one more signal the kernel must
 * drop again when the handler returns. */
static void change_mask(int signum)
{
    (void)signum;
    sigset_t now, extra;
    ran = 1;
    sigprocmask(SIG_BLOCK, NULL, &now);
    mask_inside = sigismember(&now, SIGALRM) && sigismember(&now, SIGUSR1);
    sigemptyset(&extra);
    sigaddset(&extra, SIGUSR2);
    sigprocmask(SIG_BLOCK, &extra, NULL);
}

static ssize_t blocked_read(char *byte)
{
    ran = 0;
    arm_timer();
    return read(fds[0], byte, 1);
}

int main(void)
{
    char byte = 0;
    ssize_t got;
    int saved;

    if (pipe(fds) != 0) {
        printf("FAIL: pipe errno=%d\n", errno);
        return 1;
    }

    install(feed_reader, SA_RESTART, 0);
    got = blocked_read(&byte);
    saved = errno;
    if (got != 1 || byte != 'x' || !ran) {
        printf("FAIL: SA_RESTART read returned %zd errno=%d ran=%d\n",
               got, saved, (int)ran);
        return 1;
    }
    puts("restart: ok");

    install(note_only, 0, 0);
    got = blocked_read(&byte);
    saved = errno;
    if (got != -1 || saved != EINTR || !ran) {
        printf("FAIL: plain read returned %zd errno=%d ran=%d\n",
               got, saved, (int)ran);
        return 1;
    }
    puts("eintr: ok");

    sigset_t before, after;
    sigemptyset(&before);
    sigaddset(&before, SIGHUP);
    if (sigprocmask(SIG_SETMASK, &before, NULL) != 0) {
        printf("FAIL: sigprocmask errno=%d\n", errno);
        return 1;
    }
    install(change_mask, 0, SIGUSR1);
    got = blocked_read(&byte);
    saved = errno;
    sigprocmask(SIG_BLOCK, NULL, &after);
    if (got != -1 || saved != EINTR || !ran) {
        printf("FAIL: masked read returned %zd errno=%d ran=%d\n",
               got, saved, (int)ran);
        return 1;
    }
    if (!mask_inside) {
        puts("FAIL: the handler ran without SIGALRM and sa_mask blocked");
        return 1;
    }
    if (!sigismember(&after, SIGHUP) || sigismember(&after, SIGALRM)
        || sigismember(&after, SIGUSR1) || sigismember(&after, SIGUSR2)) {
        printf("FAIL: mask after the handler: HUP=%d ALRM=%d USR1=%d USR2=%d\n",
               sigismember(&after, SIGHUP), sigismember(&after, SIGALRM),
               sigismember(&after, SIGUSR1), sigismember(&after, SIGUSR2));
        return 1;
    }
    puts("mask: ok");

    /* SA_RESETHAND is the top bit of an int, which musl widens. */
    struct sigaction once = { .sa_handler = note_only, .sa_flags = SA_RESETHAND };
    struct sigaction now;
    ran = 0;
    if (sigaction(SIGUSR2, &once, NULL) != 0 || sigaction(SIGUSR2, NULL, &now) != 0) {
        printf("FAIL: SA_RESETHAND errno=%d\n", errno);
        return 1;
    }
    if (now.sa_handler != note_only || !(now.sa_flags & SA_RESETHAND) || raise(SIGUSR2) != 0 || !ran
        || sigaction(SIGUSR2, NULL, &now) != 0 || now.sa_handler != SIG_DFL) {
        puts("FAIL: SA_RESETHAND did not reset the handler");
        return 1;
    }
    puts("reset: ok");
    return 0;
}
