/*
 * Shadow-stack overflow: catch SIGSEGV on an alternate stack and leave
 * with siglongjmp, and die with a SIGSEGV wait status when there is no
 * alternate stack. The same two checks run on a non-main thread.
 *
 * The frame is large and volatile so the shadow stack, not the engine's
 * own call stack, is what runs out. A thread's default stack is smaller
 * than one frame, so its first call overflows.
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

static void __attribute__((noinline)) descend(void)
{
	volatile unsigned char frame[FRAME];
	/* The store after the call keeps the frame live, so this cannot
	 * become a loop that never moves the shadow stack. */
	frame[0] = 1;
	descend();
	frame[FRAME - 1] = frame[0];
}

static void on_overflow(int signo)
{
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
	action.sa_handler = on_overflow;
	action.sa_flags = SA_ONSTACK;
	if (sigaction(SIGSEGV, &action, 0) != 0)
		return -1;
	return 0;
}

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

/* Returns 0 when siglongjmp lands here after SIGSEGV. */
static int catch_overflow(void)
{
	saw = 0;
	if (arm() != 0)
		return 1;
	if (sigsetjmp(landing, 1) == 0)
		descend();
	return saw == SIGSEGV ? 0 : 2;
}

static void *catch_thread(void *arg)
{
	(void)arg;
	return (void *)(intptr_t)catch_overflow();
}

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

int main(void)
{
	pthread_t thread;
	void *joined = (void *)1;

	if (catch_overflow() != 0) {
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
	return 0;
}
