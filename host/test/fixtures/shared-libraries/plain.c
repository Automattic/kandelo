#include <setjmp.h>
#include <signal.h>
#include "plain.h"

int plain_counter = 41;
/* Another name of the same variable. */
extern int plain_counter_alias __attribute__((alias("plain_counter")));
/* An initial value the loader has to relocate. */
int *plain_where = &plain_counter;
const char *plain_names[3] = {"zero", "one", "two"};
int plain_events;
int plain_early;

__attribute__((constructor)) static void start(void) { plain_events = plain_counter; }

int plain_bump(void) { return ++plain_counter; }
int *plain_address(void) { return &plain_counter; }
int plain_double(int x) { return 2 * x; }
int (*plain_double_address(void))(int) { return plain_double; }

/* Only the library uses these parts of libc, not the program. */
static jmp_buf target;
static sigjmp_buf signal_target;
__attribute__((noinline)) static void jump(int x) { longjmp(target, x); }
int plain_jump(int x)
{
    sigset_t set, now;
    sigemptyset(&set);
    sigaddset(&set, SIGUSR1);
    int mask = sigsetjmp(signal_target, 1);
    if (!mask) {
        sigprocmask(SIG_BLOCK, &set, 0);
        siglongjmp(signal_target, 1);
    }
    sigprocmask(SIG_BLOCK, 0, &now);
    int value = setjmp(target);
    if (!value) jump(x);
    return sigismember(&now, SIGUSR1) ? -1 : value;
}
