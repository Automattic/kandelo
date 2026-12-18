#define _GNU_SOURCE
#include <errno.h>
#include <pthread.h>
#include <setjmp.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/time.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static sigjmp_buf target;
static volatile sig_atomic_t mode;
static volatile sig_atomic_t deliveries;
static volatile sig_atomic_t alt_used;
static volatile sig_atomic_t nodefer_used;
static volatile sig_atomic_t caught_child;
static uintptr_t alt_start, alt_end;
static uint32_t work;
static int thread_ready, thread_caught, thread_unblock, peer_ready, peer_exit;
static _Thread_local int target_thread;
static int sigterm_ack_fd;

#define CHECK(e) do { if (!(e)) { fprintf(stderr, "FAIL %d errno=%d: %s\n", __LINE__, errno, #e); _Exit(1); } } while (0)

static void handler(int signal, siginfo_t *info, void *context)
{
    char local;
    sigset_t mask;
    (void)context;
    if (signal != SIGALRM || info->si_signo != SIGALRM) _exit(61);
    deliveries++;
    alt_used = (uintptr_t)&local >= alt_start && (uintptr_t)&local < alt_end;
    if (sigprocmask(SIG_SETMASK, NULL, &mask) == 0)
        nodefer_used = (sigismember(&mask, SIGALRM) == 0 &&
                        sigismember(&mask, SIGUSR1) == 1);
    if (mode == 1) siglongjmp(target, 17);
    if (mode == 2) {
        pid_t child = fork();
        if (child < 0) _exit(62);
        caught_child = child;
        static const char message[] = "handler fork child\n";
        if (child == 0 && write(STDOUT_FILENO, message, sizeof(message) - 1) != sizeof(message) - 1)
            _exit(63);
    }
}

__attribute__((noinline, export_name("__kandelo_async_poll_crunch")))
uint32_t crunch(uint32_t value, sig_atomic_t expected)
{
    while (deliveries < expected) {
        for (unsigned int i = 0; i < 4096; i++) value = value * 1664525u + 1013904223u;
        __asm__ __volatile__("" : "+r"(value));
    }
    return value;
}

static void run(int which)
{
    mode = which;
    deliveries = alt_used = nodefer_used = 0;
    caught_child = -1;
    int jumped = sigsetjmp(target, 1);
    if (!jumped) {
        alarm(1);
        work = crunch(work, 1);
    }
    if (which == 2 && caught_child == 0) _exit(73);
    CHECK(deliveries == 1 && alt_used && nodefer_used);
    CHECK(jumped == (which == 1 ? 17 : 0));
    sigset_t mask;
    CHECK(sigprocmask(SIG_SETMASK, NULL, &mask) == 0 && !sigismember(&mask, SIGUSR1));
    if (which == 2) {
        int status;
        CHECK(caught_child > 0 && waitpid(caught_child, &status, 0) == caught_child);
        CHECK(WIFEXITED(status) && WEXITSTATUS(status) == 73);
    }
}

static void run_periodic(void)
{
    const struct itimerval periodic = {
        .it_interval = { .tv_usec = 30000 },
        .it_value = { .tv_usec = 30000 },
    };
    const struct itimerval disarmed = { 0 };
    struct itimerval old;

    mode = 0;
    deliveries = 0;
    CHECK(setitimer(ITIMER_REAL, &periodic, NULL) == 0);
    work = crunch(work, 3);
    CHECK(setitimer(ITIMER_REAL, &disarmed, &old) == 0);
    CHECK(old.it_interval.tv_sec == 0 && old.it_interval.tv_usec == 30000);
    CHECK(deliveries >= 3);
    puts("periodic ITIMER_REAL PASS");
}

__attribute__((noinline, export_name("__kandelo_async_poll_forever")))
void spin_forever(void)
{
    for (;;) __asm__ __volatile__("");
}

static void run_default_action(void)
{
    pid_t child = fork();
    CHECK(child >= 0);
    if (child == 0) {
        const struct itimerval once = { .it_value = { .tv_usec = 30000 } };
        CHECK(signal(SIGALRM, SIG_DFL) != SIG_ERR);
        CHECK(setitimer(ITIMER_REAL, &once, NULL) == 0);
        spin_forever();
    }
    int status;
    CHECK(waitpid(child, &status, 0) == child);
    CHECK(WIFSIGNALED(status) && WTERMSIG(status) == SIGALRM);
    puts("busy default SIGALRM PASS");
}

static void sigterm_handler(int signum)
{
    if (signum != SIGTERM || write(sigterm_ack_fd, "h", 1) != 1) _exit(69);
}

static void run_reset_handler(void)
{
    const struct timespec settle = { .tv_nsec = 50 * 1000 * 1000 };
    int ready[2];
    int status;
    char token;
    CHECK(pipe(ready) == 0);
    pid_t child = fork();
    CHECK(child >= 0);
    if (child == 0) {
        CHECK(close(ready[0]) == 0);
        sigterm_ack_fd = ready[1];
        struct sigaction action = { .sa_handler = sigterm_handler, .sa_flags = SA_RESETHAND };
        sigemptyset(&action.sa_mask);
        CHECK(sigaction(SIGTERM, &action, NULL) == 0);
        CHECK(write(ready[1], "r", 1) == 1);
        spin_forever();
    }
    CHECK(close(ready[1]) == 0);
    CHECK(read(ready[0], &token, 1) == 1 && token == 'r');
    CHECK(nanosleep(&settle, NULL) == 0);
    CHECK(kill(child, SIGTERM) == 0);
    CHECK(read(ready[0], &token, 1) == 1 && token == 'h');
    CHECK(nanosleep(&settle, NULL) == 0);
    CHECK(kill(child, SIGTERM) == 0);
    CHECK(waitpid(child, &status, 0) == child);
    CHECK(WIFSIGNALED(status) && WTERMSIG(status) == SIGTERM);
    CHECK(close(ready[0]) == 0);
    puts("busy SIGTERM resets handler PASS");
}

static void thread_handler(int signum)
{
    if (signum != SIGUSR2 || !target_thread) _exit(64);
    __atomic_store_n(&thread_caught, 1, __ATOMIC_RELEASE);
}

__attribute__((export_name("__kandelo_async_poll_thread")))
void *spin_for_thread_signal(void *mask_signal)
{
    sigset_t signals;
    if (mask_signal) {
        sigemptyset(&signals);
        sigaddset(&signals, SIGUSR2);
        CHECK(pthread_sigmask(SIG_BLOCK, &signals, NULL) == 0);
    }
    target_thread = 1;
    __atomic_store_n(&thread_ready, 1, __ATOMIC_RELEASE);
    if (mask_signal) {
        while (!__atomic_load_n(&thread_unblock, __ATOMIC_ACQUIRE))
            __asm__ __volatile__("");
        sigset_t pending;
        CHECK(!__atomic_load_n(&thread_caught, __ATOMIC_ACQUIRE));
        CHECK(sigpending(&pending) == 0 && sigismember(&pending, SIGUSR2) == 1);
        CHECK(pthread_sigmask(SIG_UNBLOCK, &signals, NULL) == 0);
    }
    while (!__atomic_load_n(&thread_caught, __ATOMIC_ACQUIRE)) {
        __asm__ __volatile__("");
    }
    return NULL;
}

__attribute__((export_name("__kandelo_async_poll_peer")))
void *spin_as_signal_peer(void *unused)
{
    (void)unused;
    __atomic_store_n(&peer_ready, 1, __ATOMIC_RELEASE);
    while (!__atomic_load_n(&peer_exit, __ATOMIC_ACQUIRE))
        __asm__ __volatile__("");
    return NULL;
}

static void run_thread_signal(int masked)
{
    pthread_t thread, peer;
    CHECK(signal(SIGUSR2, thread_handler) != SIG_ERR);
    __atomic_store_n(&thread_ready, 0, __ATOMIC_RELAXED);
    __atomic_store_n(&thread_caught, 0, __ATOMIC_RELAXED);
    if (masked) CHECK(pthread_create(&peer, NULL, spin_as_signal_peer, NULL) == 0);
    CHECK(pthread_create(&thread, NULL, spin_for_thread_signal, (void *)(uintptr_t)masked) == 0);
    while (!__atomic_load_n(&thread_ready, __ATOMIC_ACQUIRE))
        __asm__ __volatile__("");
    if (masked) {
        while (!__atomic_load_n(&peer_ready, __ATOMIC_ACQUIRE))
            __asm__ __volatile__("");
    }
    CHECK(pthread_kill(thread, SIGUSR2) == 0);
    if (masked) __atomic_store_n(&thread_unblock, 1, __ATOMIC_RELEASE);
    CHECK(pthread_join(thread, NULL) == 0);
    if (masked) {
        __atomic_store_n(&peer_exit, 1, __ATOMIC_RELEASE);
        CHECK(pthread_join(peer, NULL) == 0);
    }
    puts(masked ? "busy directed signal remains pending on masked thread PASS" : "busy directed signal PASS");
}

static void continued_child_handler(int signum)
{
    _exit(signum == SIGUSR1 ? 74 : 66);
}

static void *spin_job_control_sibling(void *delay_boundary)
{
    __atomic_store_n(&thread_ready, 1, __ATOMIC_RELEASE);
    if (delay_boundary) {
        /* Give the parent a window to observe that the sibling has yet to
         * enter its first signal poll, without making a guest syscall. */
        int result = __builtin_wasm_memory_atomic_wait32(&thread_ready, 1, 1500000000);
        if (result != 2) _exit(68);
    }
    spin_forever();
    return NULL;
}

static void run_job_control(int delay_boundary)
{
    int ready[2];
    int status;
    char token;
    CHECK(pipe(ready) == 0);
    pid_t child = fork();
    CHECK(child >= 0);
    if (child == 0) {
        CHECK(close(ready[0]) == 0);
        CHECK(setpgid(0, 0) == 0);
        CHECK(signal(SIGUSR1, continued_child_handler) != SIG_ERR);
        pthread_t sibling;
        __atomic_store_n(&thread_ready, 0, __ATOMIC_RELAXED);
        CHECK(pthread_create(&sibling, NULL, spin_job_control_sibling, (void *)(uintptr_t)delay_boundary) == 0);
        while (!__atomic_load_n(&thread_ready, __ATOMIC_ACQUIRE))
            __asm__ __volatile__("");
        CHECK(write(ready[1], "r", 1) == 1);
        spin_forever();
        _exit(67);
    }
    CHECK(close(ready[1]) == 0);
    CHECK(read(ready[0], &token, 1) == 1 && token == 'r');
    CHECK(close(ready[0]) == 0);
    const struct timespec startup = { .tv_nsec = 50 * 1000 * 1000 };
    CHECK(nanosleep(&startup, NULL) == 0);
    CHECK(kill(child, SIGTSTP) == 0);
    if (delay_boundary)
        CHECK(waitpid(child, &status, WUNTRACED | WNOHANG) == 0);
    CHECK(waitpid(child, &status, WUNTRACED) == child);
    CHECK(WIFSTOPPED(status) && WSTOPSIG(status) == SIGTSTP);
    CHECK(kill(child, SIGUSR1) == 0);
    CHECK(waitpid(child, &status, WNOHANG) == 0);
    CHECK(kill(child, SIGCONT) == 0);
    CHECK(waitpid(child, &status, 0) == child);
    CHECK(WIFEXITED(status) && WEXITSTATUS(status) == 74);
    puts(delay_boundary ? "SIGTSTP waits for sibling boundary PASS" : "busy SIGTSTP SIGCONT PASS");
}

static void pty_handler(int signum)
{
    if (signum != SIGINT) _exit(65);
    siglongjmp(target, 19);
}

static void run_pty_signal(int caught)
{
    static const char ready[] = "busy pty READY\n";
    CHECK(isatty(STDIN_FILENO));
    CHECK(signal(SIGINT, caught ? pty_handler : SIG_DFL) != SIG_ERR);
    int jumped = sigsetjmp(target, 1);
    if (!jumped) {
        CHECK(write(STDOUT_FILENO, ready, sizeof(ready) - 1) == sizeof(ready) - 1);
        spin_forever();
    }
    CHECK(jumped == 19);
    puts("busy pty SIGINT PASS");
}

int main(int argc, char **argv)
{
    if (argc > 1) {
        int caught = strcmp(argv[1], "pty") == 0;
        CHECK(caught || strcmp(argv[1], "pty-default") == 0);
        run_pty_signal(caught);
        return 0;
    }
    static _Alignas(16) unsigned char stack[65536];
    stack_t alternate = { .ss_sp = stack, .ss_size = sizeof(stack) };
    alt_start = (uintptr_t)stack;
    alt_end = alt_start + sizeof(stack);
    CHECK(sigaltstack(&alternate, NULL) == 0);
    struct sigaction action = { .sa_sigaction = handler, .sa_flags = SA_ONSTACK | SA_SIGINFO | SA_NODEFER };
    sigemptyset(&action.sa_mask);
    sigaddset(&action.sa_mask, SIGUSR1);
    CHECK(sigaction(SIGALRM, &action, NULL) == 0);
    run(0);
    puts("handler return PASS");
    run(1);
    puts("handler siglongjmp PASS");
    run(2);
    puts("handler fork continuation PASS");
    run_periodic();
    run_default_action();
    run_reset_handler();
    run_thread_signal(0);
    run_thread_signal(1);
    run_job_control(0);
    run_job_control(1);
    return 0;
}
