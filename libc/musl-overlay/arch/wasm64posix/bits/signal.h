#if defined(_POSIX_SOURCE) || defined(_POSIX_C_SOURCE) \
 || defined(_XOPEN_SOURCE) || defined(_GNU_SOURCE) || defined(_BSD_SOURCE)

#if defined(_XOPEN_SOURCE) || defined(_GNU_SOURCE) || defined(_BSD_SOURCE)
#define MINSIGSTKSZ 2048
/* WHY 16384, as on aarch64 Linux: musl's vfprintf inlines its float
 * formatter, whose binary128 digit buffer makes every printf call take
 * about 8.4 KiB of the shadow stack, so a handler that prints from an
 * 8 KiB alternate stack overflows it and the stack guard raises SIGSEGV. */
#define SIGSTKSZ 16384
#endif

/* Wasm has no hardware registers, so mcontext_t is a minimal placeholder.
 * The __mc_pc field is referenced via the MC_PC macro in pthread_arch.h. */
#if defined(_GNU_SOURCE) || defined(_BSD_SOURCE)
typedef struct {
	unsigned long long __mc_pc;
} mcontext_t;
#else
typedef struct {
	unsigned long long __mc_pc;
} mcontext_t;
#endif

struct sigaltstack {
	void *ss_sp;
	int ss_flags;
	size_t ss_size;
};

typedef struct __ucontext {
	unsigned long long uc_flags;
	struct __ucontext *uc_link;
	stack_t uc_stack;
	mcontext_t uc_mcontext;
	sigset_t uc_sigmask;
} ucontext_t;

#define SA_NOCLDSTOP  1
#define SA_NOCLDWAIT  2
#define SA_SIGINFO    4
#define SA_ONSTACK    0x08000000
#define SA_RESTART    0x10000000
#define SA_NODEFER    0x40000000
#define SA_RESETHAND  0x80000000
/* No SA_RESTORER on wasm */

#endif

#define SIGHUP    1
#define SIGINT    2
#define SIGQUIT   3
#define SIGILL    4
#define SIGTRAP   5
#define SIGABRT   6
#define SIGIOT    SIGABRT
#define SIGBUS    7
#define SIGFPE    8
#define SIGKILL   9
#define SIGUSR1   10
#define SIGSEGV   11
#define SIGUSR2   12
#define SIGPIPE   13
#define SIGALRM   14
#define SIGTERM   15
#define SIGSTKFLT 16
#define SIGCHLD   17
#define SIGCONT   18
#define SIGSTOP   19
#define SIGTSTP   20
#define SIGTTIN   21
#define SIGTTOU   22
#define SIGURG    23
#define SIGXCPU   24
#define SIGXFSZ   25
#define SIGVTALRM 26
#define SIGPROF   27
#define SIGWINCH  28
#define SIGIO     29
#define SIGPOLL   29
#define SIGPWR    30
#define SIGSYS    31
#define SIGUNUSED SIGSYS

#define _NSIG 65

/* POSIX.1-2024 sig2str/str2sig (Issue 8) */
#define SIG2STR_MAX 17
int sig2str(int, char *);
int str2sig(const char *, int *);
