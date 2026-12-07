/*
 * An exception thrown out of a caught signal handler and caught by the code
 * the signal interrupted leaves no handler state behind.
 *
 * POSIX says nothing about exceptions, and C++ makes a throwing handler
 * undefined. Linux defines what is observable: the exception unwinds
 * through the signal frame and skips rt_sigreturn, so the blocked mask
 * stays the handler's mask, and SS_ONSTACK follows the stack pointer back
 * off the alternate stack. Kandelo retires the handler frame (libc and
 * kernel handler depth, alternate-stack use, shadow-stack window) before
 * the exception continues; see docs/posix-status.md, sigaction().
 *
 * Modes (argv[1]):
 *   regular    handler on the thread's stack throws
 *   alternate  SA_ONSTACK handler on a sigaltstack throws
 *   nested     a handler running inside an SA_ONSTACK handler throws, and
 *              the outer handler catches it and returns normally
 *   overflow   a shadow-stack overflow's SIGSEGV handler throws, twice
 *   fork       a handler forks; child and parent each throw out of it
 *   uncaught   nothing catches the exception: std::terminate, SIGABRT
 *
 * Each passing mode prints "PASS <mode>" and exits 0, except uncaught.
 *
 * KANDELO_SIGNAL_EXCEPTION_NO_FORK leaves out the fork mode, so the raw
 * memory64 fixture needs no fork instrumentation (a wasm32-only contract).
 */
#include <initializer_list>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

/* libc's own count of caught-handler frames the thread is inside; setjmp
 * records it so longjmp can retire abandoned frames. */
extern "C" unsigned long __wasm_posix_caught_handler_depth(void);

namespace {

struct HandlerException {
    int signo;
};

enum { ALT_SIZE = 1 << 20, FRAME = 256 * 1024 };

char *alternate_stack;

[[noreturn]] void fail(const char *mode, const char *what)
{
    printf("FAIL %s: %s\n", mode, what);
    exit(1);
}

void require(bool ok, const char *mode, const char *what)
{
    if (!ok)
        fail(mode, what);
}

bool blocked(int signo)
{
    sigset_t mask;
    if (sigprocmask(SIG_SETMASK, nullptr, &mask) != 0)
        return false;
    return sigismember(&mask, signo) == 1;
}

bool on_signal_stack()
{
    stack_t current;
    return sigaltstack(nullptr, &current) == 0 && (current.ss_flags & SS_ONSTACK);
}

bool address_on_alternate_stack(const void *address)
{
    uintptr_t at = reinterpret_cast<uintptr_t>(address);
    uintptr_t low = reinterpret_cast<uintptr_t>(alternate_stack);
    return at >= low && at - low < ALT_SIZE;
}

void install_alternate_stack(const char *mode)
{
    if (!alternate_stack)
        alternate_stack = static_cast<char *>(malloc(ALT_SIZE));
    stack_t stack{};
    stack.ss_sp = alternate_stack;
    stack.ss_size = ALT_SIZE;
    require(alternate_stack && sigaltstack(&stack, nullptr) == 0, mode,
            "install alternate stack");
}

void install(int signo, void (*handler)(int), int flags, int also_block,
             const char *mode)
{
    struct sigaction action{};
    action.sa_handler = handler;
    action.sa_flags = flags;
    sigemptyset(&action.sa_mask);
    if (also_block)
        sigaddset(&action.sa_mask, also_block);
    require(sigaction(signo, &action, nullptr) == 0, mode, "sigaction");
}

void set_mask(std::initializer_list<int> signals, const char *mode)
{
    sigset_t mask;
    sigemptyset(&mask);
    for (int signo : signals)
        sigaddset(&mask, signo);
    require(sigprocmask(SIG_SETMASK, &mask, nullptr) == 0, mode, "sigprocmask");
}

/* What the handler saw on each delivery. */
struct Observation {
    unsigned long depth;
    bool onstack;
    bool address_on_alt;
};
Observation seen[2];
volatile sig_atomic_t deliveries;

void throwing_handler(int signo)
{
    int index = deliveries;
    deliveries = index + 1;
    if (index < 2)
        seen[index] = {__wasm_posix_caught_handler_depth(), on_signal_stack(),
                       address_on_alternate_stack(&index)};
    if (index == 0)
        throw HandlerException{signo};
}

/* regular and alternate: throw from the first delivery, return from the
 * second. */
int run_throw_then_return(const char *mode, bool onstack)
{
    if (onstack)
        install_alternate_stack(mode);
    install(SIGUSR1, throwing_handler, onstack ? SA_ONSTACK : 0, SIGUSR2, mode);
    set_mask({SIGTERM}, mode);
    deliveries = 0;

    int caught = 0;
    try {
        raise(SIGUSR1);
    } catch (const HandlerException &exception) {
        caught = exception.signo;
    }
    require(caught == SIGUSR1 && deliveries == 1, mode, "catch the handler's exception");
    require(seen[0].depth == 1, mode, "handler ran at depth 1");
    require(seen[0].onstack == onstack && seen[0].address_on_alt == onstack, mode,
            "handler ran on the requested stack");

    /* Linux: rt_sigreturn was skipped, so the handler's mask remains. */
    require(blocked(SIGUSR1) && blocked(SIGUSR2) && blocked(SIGTERM), mode,
            "handler mask remains after the exception");
    require(!on_signal_stack(), mode, "SS_ONSTACK clear after the exception");
    require(__wasm_posix_caught_handler_depth() == 0, mode, "handler frame retired");
    if (onstack) {
        /* The kernel no longer considers the alternate stack in use. */
        stack_t disable{};
        disable.ss_flags = SS_DISABLE;
        require(sigaltstack(&disable, nullptr) == 0, mode,
                "alternate stack can be changed after the exception");
        install_alternate_stack(mode);
    }

    require(raise(SIGUSR1) == 0 && deliveries == 1, mode,
            "second signal stays pending while blocked");
    sigset_t unblock;
    sigemptyset(&unblock);
    sigaddset(&unblock, SIGUSR1);
    require(sigprocmask(SIG_UNBLOCK, &unblock, nullptr) == 0, mode, "unblock");
    require(deliveries == 2, mode, "second delivery");
    require(seen[1].depth == 1, mode, "second delivery ran at depth 1");
    require(seen[1].onstack == onstack && seen[1].address_on_alt == onstack, mode,
            "second delivery ran on the requested stack");
    require(__wasm_posix_caught_handler_depth() == 0 && !on_signal_stack(), mode,
            "second delivery returned normally");
    require(!blocked(SIGUSR1) && blocked(SIGUSR2) && blocked(SIGTERM), mode,
            "normal return restored the pre-handler mask");
    printf("PASS %s\n", mode);
    return 0;
}

/* nested: SIGUSR2's handler runs inside SIGUSR1's SA_ONSTACK handler, on
 * the alternate stack it is already using, and throws. The outer handler
 * catches the exception and returns normally. */
volatile sig_atomic_t inner_ran;
bool outer_ok;

void inner_handler(int signo)
{
    inner_ran = __wasm_posix_caught_handler_depth() == 2 && on_signal_stack();
    throw HandlerException{signo};
}

void outer_handler(int)
{
    int caught = 0;
    try {
        raise(SIGUSR2);
    } catch (const HandlerException &exception) {
        caught = exception.signo;
    }
    char local = 0;
    outer_ok = caught == SIGUSR2 && inner_ran
        && __wasm_posix_caught_handler_depth() == 1 && on_signal_stack()
        && address_on_alternate_stack(&local) && blocked(SIGUSR1)
        && blocked(SIGUSR2);
}

int run_nested(const char *mode)
{
    install_alternate_stack(mode);
    install(SIGUSR1, outer_handler, SA_ONSTACK, 0, mode);
    install(SIGUSR2, inner_handler, 0, 0, mode);
    set_mask({}, mode);
    require(raise(SIGUSR1) == 0, mode, "raise");
    require(outer_ok, mode, "outer handler kept its own frame and stack");
    require(__wasm_posix_caught_handler_depth() == 0 && !on_signal_stack(), mode,
            "outer handler returned normally");
    require(!blocked(SIGUSR1) && !blocked(SIGUSR2), mode,
            "outer return restored the pre-handler mask");
    printf("PASS %s\n", mode);
    return 0;
}

/* overflow: the stack-fault entry has already switched to the alternate
 * stack when the handler runs. Throwing must restore the faulting
 * thread's own window and release the alternate stack. */
volatile sig_atomic_t overflow_on_alt;

void __attribute__((noinline)) descend()
{
    volatile unsigned char frame[FRAME];
    __asm__ volatile("" : : "r"(frame) : "memory");
    frame[0] = 1;
    descend();
    frame[FRAME - 1] = frame[0];
}

void overflow_handler(int signo, siginfo_t *info, void *)
{
    char local = 0;
    overflow_on_alt = info->si_code == SEGV_MAPERR && on_signal_stack()
        && address_on_alternate_stack(&local);
    throw HandlerException{signo};
}

int run_overflow(const char *mode)
{
    install_alternate_stack(mode);
    struct sigaction action{};
    action.sa_sigaction = overflow_handler;
    action.sa_flags = SA_ONSTACK | SA_SIGINFO;
    sigemptyset(&action.sa_mask);
    require(sigaction(SIGSEGV, &action, nullptr) == 0, mode, "sigaction");
    set_mask({}, mode);

    /* descend only calls itself, so the compiler infers that it cannot
     * throw and would delete this try. Only the signal makes it throw, as
     * with any synchronous signal on Linux (GCC's -fnon-call-exceptions);
     * an opaque call keeps the handler. */
    void (*volatile overflow)() = descend;
    for (int round = 0; round < 2; round++) {
        overflow_on_alt = 0;
        int caught = 0;
        try {
            overflow();
        } catch (const HandlerException &exception) {
            caught = exception.signo;
        }
        require(caught == SIGSEGV && overflow_on_alt, mode,
                "overflow handler ran on the alternate stack and threw");
        require(__wasm_posix_caught_handler_depth() == 0 && !on_signal_stack(), mode,
                "overflow handler frame retired");
        /* Linux keeps the handler mask: SIGSEGV is still blocked, and a
         * blocked synchronous SIGSEGV would kill the process. */
        require(blocked(SIGSEGV), mode, "handler mask remains after the exception");
        set_mask({}, mode);
    }
    printf("PASS %s\n", mode);
    return 0;
}

#ifndef KANDELO_SIGNAL_EXCEPTION_NO_FORK
/* fork: the handler forks. Child and parent both leave the handler with an
 * exception; the child reports its own checks through its exit status. */
volatile pid_t forked;

void forking_handler(int signo)
{
    forked = fork();
    throw HandlerException{signo};
}

int run_fork(const char *mode)
{
    install(SIGUSR1, forking_handler, 0, 0, mode);
    set_mask({}, mode);
    int caught = 0;
    try {
        raise(SIGUSR1);
    } catch (const HandlerException &exception) {
        caught = exception.signo;
    }
    bool ok = caught == SIGUSR1 && __wasm_posix_caught_handler_depth() == 0
        && blocked(SIGUSR1);
    if (forked == 0)
        _exit(ok ? 0 : 3);
    require(forked > 0, mode, "fork in handler");
    require(ok, mode, "parent caught the handler's exception");
    int status = 0;
    require(waitpid(forked, &status, 0) == forked, mode, "waitpid");
    require(WIFEXITED(status) && WEXITSTATUS(status) == 0, mode,
            "child caught the handler's exception");
    printf("PASS %s\n", mode);
    return 0;
}
#endif

/* uncaught: as on Linux, an exception no frame catches reaches
 * std::terminate, which aborts. */
int run_uncaught(const char *mode)
{
    install(SIGUSR1, throwing_handler, 0, 0, mode);
    set_mask({}, mode);
    deliveries = 0;
    raise(SIGUSR1);
    fail(mode, "raise returned after an uncaught exception");
}

} // namespace

int main(int argc, char **argv)
{
    setvbuf(stdout, nullptr, _IONBF, 0);
    if (argc != 2) {
        fprintf(stderr, "usage: %s regular|alternate|nested|overflow|fork|uncaught\n",
                argv[0]);
        return 2;
    }
    const char *mode = argv[1];
    if (!strcmp(mode, "regular"))
        return run_throw_then_return(mode, false);
    if (!strcmp(mode, "alternate"))
        return run_throw_then_return(mode, true);
    if (!strcmp(mode, "nested"))
        return run_nested(mode);
    if (!strcmp(mode, "overflow"))
        return run_overflow(mode);
#ifndef KANDELO_SIGNAL_EXCEPTION_NO_FORK
    if (!strcmp(mode, "fork"))
        return run_fork(mode);
#endif
    if (!strcmp(mode, "uncaught"))
        return run_uncaught(mode);
    fprintf(stderr, "unknown mode %s\n", mode);
    return 2;
}
