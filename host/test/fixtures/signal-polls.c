/* Signals for threads that compute and make no system call.
 * Each case is one run of the program: `signal-polls <case>`. */
#define _GNU_SOURCE
#include <errno.h>
#include <pthread.h>
#include <setjmp.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/time.h>
#include <sys/wait.h>
#include <unistd.h>

#define CHECK(condition) do { \
	if (!(condition)) { \
		fprintf(stderr, "line %d: %s failed (errno=%d: %s)\n", \
			__LINE__, #condition, errno, strerror(errno)); \
		_exit(1); \
	} \
} while (0)

static volatile sig_atomic_t caught[_NSIG];
/* Set by a thread that is to get a signal, once it computes. */
static int computing;
static uint32_t work;

static void count(int signum)
{
	caught[signum]++;
}

static void catch(int signum, void (*handler)(int), int flags)
{
	struct sigaction action = { .sa_handler = handler, .sa_flags = flags };
	CHECK(sigaction(signum, &action, NULL) == 0);
}

/* Compute until `signum` was caught `times`. */
__attribute__((noinline))
static void compute_until(int signum, int times)
{
	while (caught[signum] < times) {
		for (int round = 0; round < 4096; round++)
			work = work * 1664525u + 1013904223u;
		__atomic_store_n(&computing, 1, __ATOMIC_RELEASE);
	}
}

__attribute__((noinline))
static void compute_forever(void)
{
	for (;;)
		__atomic_store_n(&computing, 1, __ATOMIC_RELEASE);
}

static void wait_until_it_computes(void)
{
	while (!__atomic_load_n(&computing, __ATOMIC_ACQUIRE)) {}
}

static void alarm_in(int milliseconds, int again)
{
	const struct itimerval when = {
		.it_value = { .tv_usec = milliseconds * 1000 },
		.it_interval = { .tv_usec = again ? milliseconds * 1000 : 0 },
	};
	CHECK(setitimer(ITIMER_REAL, &when, NULL) == 0);
}

/* A thread that takes no signals says on `fd` that the main one computes. */
static void *say_ready(void *fd)
{
	wait_until_it_computes();
	CHECK(write((int)(intptr_t)fd, "READY\n", 6) == 6);
	return NULL;
}

static void say_ready_later(int fd)
{
	sigset_t all, before;
	pthread_t thread;
	sigfillset(&all);
	CHECK(pthread_sigmask(SIG_SETMASK, &all, &before) == 0);
	CHECK(pthread_create(&thread, NULL, say_ready, (void *)(intptr_t)fd) == 0);
	CHECK(pthread_sigmask(SIG_SETMASK, &before, NULL) == 0);
}

/* A child that runs `compute`, and computes when this returns. Returns its
 * ID, and in `output` what it writes. */
static pid_t start(void (*compute)(int output), int *output)
{
	int ends[2];
	char ready[6];
	CHECK(pipe(ends) == 0);
	pid_t child = fork();
	CHECK(child >= 0);
	if (child == 0) {
		CHECK(close(ends[0]) == 0);
		say_ready_later(ends[1]);
		compute(ends[1]);
		_exit(0);
	}
	CHECK(close(ends[1]) == 0);
	CHECK(read(ends[0], ready, 6) == 6);
	*output = ends[0];
	return child;
}

static int status_of(pid_t child)
{
	int status;
	CHECK(waitpid(child, &status, 0) == child);
	return status;
}

static void expect_success(pid_t child)
{
	int status = status_of(child);
	CHECK(WIFEXITED(status) && WEXITSTATUS(status) == 0);
}

/* --- */

static char alternate[65536];

static void on_alternate_stack(int signum, siginfo_t *info, void *context)
{
	char here;
	sigset_t mask;
	(void)context;
	CHECK(signum == SIGALRM && info->si_signo == SIGALRM);
	CHECK(&here >= alternate && &here < alternate + sizeof(alternate));
	CHECK(sigprocmask(SIG_SETMASK, NULL, &mask) == 0);
	CHECK(!sigismember(&mask, SIGALRM) && sigismember(&mask, SIGUSR1));
	caught[SIGALRM]++;
}

static void run_alarm(void)
{
	stack_t stack = { .ss_sp = alternate, .ss_size = sizeof(alternate) };
	struct sigaction action = {
		.sa_sigaction = on_alternate_stack,
		.sa_flags = SA_ONSTACK | SA_SIGINFO | SA_NODEFER,
	};
	sigset_t mask;
	CHECK(sigaltstack(&stack, NULL) == 0);
	sigaddset(&action.sa_mask, SIGUSR1);
	CHECK(sigaction(SIGALRM, &action, NULL) == 0);
	alarm(1);
	compute_until(SIGALRM, 1);
	CHECK(sigprocmask(SIG_SETMASK, NULL, &mask) == 0 && !sigismember(&mask, SIGUSR1));
}

static void run_interval(void)
{
	catch(SIGALRM, count, 0);
	alarm_in(30, 1);
	compute_until(SIGALRM, 3);
}

/* --- */

static sigjmp_buf target;

static void jump(int signum)
{
	siglongjmp(target, signum);
}

static void run_siglongjmp(void)
{
	/* `volatile`: it changes between the two. */
	volatile int round = 0;
	catch(SIGALRM, jump, 0);
	int jumped = sigsetjmp(target, 1);
	CHECK(jumped == (round ? SIGALRM : 0));
	/* Again, as the signal is blocked while its handler runs. */
	if (round < 2) {
		round++;
		alarm_in(30, 0);
		compute_forever();
	}
}

/* --- */

static pid_t forked = -1;

static void fork_once(int signum)
{
	caught[signum]++;
	if (forked >= 0)
		return;
	forked = fork();
	CHECK(forked >= 0);
	/* The child has no timer of its parent's. */
	if (forked == 0)
		alarm_in(30, 0);
}

static void run_fork_in_handler(void)
{
	catch(SIGALRM, fork_once, 0);
	alarm_in(30, 0);
	compute_until(SIGALRM, 1);
	if (forked == 0) {
		compute_until(SIGALRM, 2);
		_exit(0);
	}
	expect_success(forked);
}

/* The child's only thread has another channel than the one that forked. Both
 * fork inside a loop, so the child goes on in the middle of one. */
static void *fork_while_computing(void *unused)
{
	/* `volatile`: the compiler must not unroll the loop. */
	static volatile int rounds = 2;
	for (int round = 0; round < rounds; round++) {
		pid_t child = fork();
		CHECK(child >= 0);
		if (child == 0) {
			alarm_in(30, 0);
			while (caught[SIGALRM] < 1)
				__atomic_store_n(&computing, 1, __ATOMIC_RELEASE);
			_exit(0);
		}
		expect_success(child);
	}
	return unused;
}

static void run_fork_in_thread(void)
{
	pthread_t thread;
	catch(SIGALRM, count, 0);
	CHECK(pthread_create(&thread, NULL, fork_while_computing, NULL) == 0);
	CHECK(pthread_join(thread, NULL) == 0);
}

/* --- */

static void *compute_as_target(void *signum)
{
	compute_until((int)(intptr_t)signum, 1);
	return NULL;
}

static void run_thread(void)
{
	pthread_t thread;
	catch(SIGUSR2, count, 0);
	CHECK(pthread_create(&thread, NULL, compute_as_target, (void *)SIGUSR2) == 0);
	wait_until_it_computes();
	CHECK(pthread_kill(thread, SIGUSR2) == 0);
	CHECK(pthread_join(thread, NULL) == 0);
}

/* --- */

__attribute__((noinline))
static unsigned call_again(unsigned depth)
{
	if (depth == 0 || caught[SIGALRM])
		return 1;
	return call_again(depth - 1) + call_again(depth - 1);
}

static void run_recursion(void)
{
	catch(SIGALRM, count, 0);
	alarm_in(30, 0);
	work = call_again(200);
	CHECK(caught[SIGALRM] == 1);
}

/* --- */

/* A handler that computes until the next signal comes. */
static void count_and_wait_for_next(int signum)
{
	caught[signum]++;
	compute_until(SIGUSR2, 1);
}

static void *compute_beside(void *unused)
{
	wait_until_it_computes();
	compute_forever();
	return unused;
}

static void compute_until_both(int output)
{
	pthread_t thread;
	(void)output;
	catch(SIGUSR1, count_and_wait_for_next, 0);
	catch(SIGUSR2, count, 0);
	CHECK(pthread_create(&thread, NULL, compute_beside, NULL) == 0);
	compute_until(SIGUSR1, 1);
}

static void run_stop(void)
{
	int output, status;
	pid_t child = start(compute_until_both, &output);
	CHECK(kill(child, SIGTSTP) == 0);
	CHECK(waitpid(child, &status, WUNTRACED) == child);
	CHECK(WIFSTOPPED(status) && WSTOPSIG(status) == SIGTSTP);
	/* Both are pending when it goes on. */
	CHECK(kill(child, SIGUSR1) == 0 && kill(child, SIGUSR2) == 0);
	CHECK(waitpid(child, &status, WNOHANG) == 0);
	CHECK(kill(child, SIGCONT) == 0);
	CHECK(waitpid(child, &status, WCONTINUED) == child && WIFCONTINUED(status));
	expect_success(child);
}

/* --- */

static int reset_output;

static void say_caught(int signum)
{
	(void)signum;
	CHECK(write(reset_output, "c", 1) == 1);
}

static void compute_until_ended(int output)
{
	reset_output = output;
	catch(SIGTERM, say_caught, SA_RESETHAND);
	compute_forever();
}

static void run_reset(void)
{
	char byte;
	int output, status;
	pid_t child = start(compute_until_ended, &output);
	CHECK(kill(child, SIGTERM) == 0);
	CHECK(read(output, &byte, 1) == 1 && byte == 'c');
	CHECK(kill(child, SIGTERM) == 0);
	status = status_of(child);
	CHECK(WIFSIGNALED(status) && WTERMSIG(status) == SIGTERM);
}

/* --- */

/* The test types the interrupt character after "READY". */
static void run_terminal(void)
{
	CHECK(isatty(STDIN_FILENO));
	catch(SIGINT, jump, 0);
	if (sigsetjmp(target, 1) == 0) {
		say_ready_later(STDOUT_FILENO);
		compute_forever();
	}
}

int main(int argc, char **argv)
{
	static const struct { const char *name; void (*run)(void); } cases[] = {
		{ "alarm", run_alarm },
		{ "interval", run_interval },
		{ "siglongjmp", run_siglongjmp },
		{ "fork-in-handler", run_fork_in_handler },
		{ "fork-in-thread", run_fork_in_thread },
		{ "thread", run_thread },
		{ "recursion", run_recursion },
		{ "stop", run_stop },
		{ "reset", run_reset },
		{ "terminal", run_terminal },
	};
	CHECK(argc == 2);
	for (size_t i = 0; i < sizeof(cases) / sizeof(*cases); i++) {
		if (strcmp(argv[1], cases[i].name) != 0)
			continue;
		cases[i].run();
		printf("PASS %s\n", argv[1]);
		return 0;
	}
	fprintf(stderr, "no case %s\n", argv[1]);
	return 2;
}
