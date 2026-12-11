/*
 * Shadow-stack overflow: catch SIGSEGV on an alternate stack and leave
 * with siglongjmp, and die with a SIGSEGV wait status when there is no
 * alternate stack. The same two checks run on a non-main thread.
 *
 * The frame is large and volatile so the shadow stack, not the engine's
 * own call stack, is what runs out. A thread's default stack is smaller
 * than one frame, so its first call overflows.
 *
 * -DSTACK_GUARD_NO_FORK leaves out the cases that need fork(). Such a
 * program cannot fork, so the SDK link step inserts its checks instead of
 * preparation.
 */
#include <pthread.h>
#include <stdint.h>
#include <setjmp.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

enum { FRAME = 256 * 1024, ALT = 1 << 20 };

static sigjmp_buf landing;
static volatile sig_atomic_t saw;
static volatile sig_atomic_t on_alt_stack;

static void __attribute__((noinline)) descend(void)
{
	volatile unsigned char frame[FRAME];
	/* Publish the whole array's address. Otherwise an optimizer keeps only
	 * the two bytes used below and the frame shrinks to a few bytes, so a
	 * browser's smaller engine stack runs out before the shadow stack. */
	__asm__ volatile("" : : "r"(frame) : "memory");
	/* The store after the call keeps the frame live, so this cannot
	 * become a loop that never moves the shadow stack. */
	frame[0] = 1;
	descend();
	frame[FRAME - 1] = frame[0];
}

static void on_overflow(int signo, siginfo_t *info, void *context)
{
	stack_t current;
	sigset_t mask;
	(void)context;
	on_alt_stack = info->si_code == SEGV_MAPERR
		&& sigaltstack(0, &current) == 0
		&& (current.ss_flags & SS_ONSTACK)
		&& (uintptr_t)&current >= (uintptr_t)current.ss_sp
		&& (uintptr_t)&current - (uintptr_t)current.ss_sp < current.ss_size
		&& sigprocmask(SIG_SETMASK, 0, &mask) == 0
		&& sigismember(&mask, SIGSEGV) == 1;
	saw = signo;
	siglongjmp(landing, 1);
}

static int arm(void)
{
	stack_t stack;
	struct sigaction action;

	memset(&stack, 0, sizeof stack);
	stack.ss_sp = malloc(ALT);
	stack.ss_size = ALT;
	if (!stack.ss_sp || sigaltstack(&stack, 0) != 0)
		return -1;
	memset(&action, 0, sizeof action);
	action.sa_sigaction = on_overflow;
	action.sa_flags = SA_ONSTACK | SA_SIGINFO;
	if (sigaction(SIGSEGV, &action, 0) != 0)
		return -1;
	return 0;
}

#ifndef STACK_GUARD_NO_FORK
static void disarm(void)
{
	stack_t stack;
	struct sigaction action;

	memset(&action, 0, sizeof action);
	action.sa_handler = SIG_DFL;
	sigaction(SIGSEGV, &action, 0);
	memset(&stack, 0, sizeof stack);
	stack.ss_flags = SS_DISABLE;
	sigaltstack(&stack, 0);
}
#endif

/* Returns 0 when siglongjmp lands here after SIGSEGV. */
static int catch_overflow(void (*trigger)(void))
{
	stack_t current;
	saw = 0;
	on_alt_stack = 0;
	if (arm() != 0)
		return 1;
	if (sigsetjmp(landing, 1) == 0)
		trigger();
	return saw == SIGSEGV && on_alt_stack && sigaltstack(0, &current) == 0
		&& !(current.ss_flags & SS_ONSTACK) ? 0 : 2;
}

static void *catch_thread(void *arg)
{
	(void)arg;
	stack_t current;
	if (sigaltstack(0, &current) != 0 || !(current.ss_flags & SS_DISABLE))
		return (void *)1;
	return (void *)(intptr_t)catch_overflow(descend);
}

#ifndef STACK_GUARD_NO_FORK
static void *die_thread(void *arg)
{
	(void)arg;
	descend();
	return 0;
}

static int wait_for_sigsegv(pid_t child)
{
	int status = 0;
	if (waitpid(child, &status, 0) != child)
		return 1;
	if (!WIFSIGNALED(status) || WTERMSIG(status) != SIGSEGV)
		return 2;
	return 0;
}

static int die_overflow(void)
{
	pid_t child = fork();
	if (child < 0)
		return 1;
	if (child == 0) {
		disarm();
		descend();
		_exit(3);
	}
	return wait_for_sigsegv(child);
}

static int die_on_thread(void)
{
	pid_t child = fork();
	pthread_t thread;
	if (child < 0)
		return 1;
	if (child == 0) {
		disarm();
		if (pthread_create(&thread, 0, die_thread, 0) != 0)
			_exit(4);
		pthread_join(thread, 0);
		_exit(5);
	}
	return wait_for_sigsegv(child);
}

static void overflow_on_signal(int signo)
{
	(void)signo;
	descend();
}

static int die_on_active_alt_stack(void)
{
	pid_t child = fork();
	if (child < 0)
		return 1;
	if (child == 0) {
		struct sigaction action = {.sa_handler = overflow_on_signal, .sa_flags = SA_ONSTACK};
		if (arm() != 0 || sigaction(SIGUSR1, &action, 0) != 0)
			_exit(6);
		if (sigsetjmp(landing, 1) == 0)
			raise(SIGUSR1);
		_exit(7);
	}
	return wait_for_sigsegv(child);
}

static int check_exit_status(void)
{
	int status;
	pid_t child = fork();
	if (child < 0)
		return 1;
	if (child == 0)
		_exit(0x4b44530b);
	return waitpid(child, &status, 0) != child || !WIFEXITED(status) || WEXITSTATUS(status) != 11;
}
#endif

#if __SIZEOF_POINTER__ == 8
__asm__(".globaltype __stack_limit, i64\n");
#else
__asm__(".globaltype __stack_limit, i32\n");
#endif

static volatile int leaf_value;

static void __attribute__((noinline)) use_leaf_frame(void)
{
	volatile int local = leaf_value;
	leaf_value = local + 1;
}

static void __attribute__((noinline)) use_leaf_at_limit(void)
{
	uintptr_t saved_limit;
	/* Place the logical bound at this frame without exhausting the real
	 * stack. A compiler red-zone store would escape the guard and return. */
	__asm__ volatile(
		"global.get __stack_limit\nlocal.set %0\n"
		"global.get __stack_pointer\nglobal.set __stack_limit"
		: "=r"(saved_limit) :: "memory");
	use_leaf_frame();
	__asm__ volatile("local.get %0\nglobal.set __stack_limit" :: "r"(saved_limit) : "memory");
}

int main(void)
{
	pthread_t thread;
	void *joined = (void *)1;

	if (catch_overflow(descend) != 0) {
		fprintf(stderr, "FAIL catch\n");
		return 1;
	}
	printf("PASS stack overflow catch\n");

	if (pthread_create(&thread, 0, catch_thread, 0) != 0 ||
	    pthread_join(thread, &joined) != 0 || joined != 0) {
		fprintf(stderr, "FAIL catch-thread\n");
		return 2;
	}
	printf("PASS stack overflow catch-thread\n");

#ifdef STACK_GUARD_NO_FORK
	if (catch_overflow(use_leaf_at_limit) != 0 || leaf_value != 0) {
		fprintf(stderr, "FAIL leaf frame\n");
		return 5;
	}
	printf("PASS leaf frame\n");
#else
	/* The catches above installed a handler. The child drops it. */
	if (die_overflow() != 0) {
		fprintf(stderr, "FAIL die\n");
		return 3;
	}
	printf("PASS stack overflow die\n");

	if (die_on_thread() != 0) {
		fprintf(stderr, "FAIL die-thread\n");
		return 4;
	}
	printf("PASS stack overflow die-thread\n");
	if (catch_overflow(use_leaf_at_limit) != 0 || leaf_value != 0) {
		fprintf(stderr, "FAIL leaf frame\n");
		return 5;
	}
	if (die_on_active_alt_stack() != 0) {
		fprintf(stderr, "FAIL active alternate stack\n");
		return 6;
	}
	if (check_exit_status() != 0) {
		fprintf(stderr, "FAIL normal exit status\n");
		return 7;
	}
	printf("PASS leaf frame, active alternate stack, and normal exit status\n");
#endif
	return 0;
}
