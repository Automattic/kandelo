/*
 * A vfork child runs in its parent's memory. It and the parent's other threads
 * must be able to wait for each other there, as for a lock that one of them
 * holds.
 *
 * FUTEX_WAKE says how many it woke, so both sides know without a delay that
 * the other one slept and was woken.
 */
#include <pthread.h>
#include <stdatomic.h>
#include <stdio.h>
#include <sched.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define FUTEX_WAIT 0
#define FUTEX_WAKE 1

static _Atomic int child_waits, parent_waits, child;

static void sleep_on(_Atomic int *word)
{
	while (!atomic_load(word)) syscall(SYS_futex, word, FUTEX_WAIT, 0, 0);
}

/* Changes the word only when somebody sleeps on it. */
static void wake_sleeper(_Atomic int *word, const char *who)
{
	time_t end = time(0) + 10;
	while (syscall(SYS_futex, word, FUTEX_WAKE, 1) != 1) {
		if (time(0) > end) {
			printf("FAIL: %s never woke the other\n", who);
			fflush(stdout);
			_exit(1);
		}
		sched_yield();
	}
	atomic_store(word, 1);
	/* It may have looked again before the word changed. */
	syscall(SYS_futex, word, FUTEX_WAKE, 1);
}

static void *start_child(void *status)
{
	int pid = vfork();
	if (!pid) {
		atomic_store(&child, getpid());
		sleep_on(&child_waits);
		wake_sleeper(&parent_waits, "the child");
		_exit(7);
	}
	if (pid < 0 || waitpid(pid, status, 0) != pid) *(int *)status = -1;
	return 0;
}

int main(void)
{
	pthread_t thread;
	int status;
	if (pthread_create(&thread, 0, start_child, &status)) return 1;
	while (!atomic_load(&child)) sched_yield();
	wake_sleeper(&child_waits, "the parent");
	sleep_on(&parent_waits);
	if (pthread_join(thread, 0) || !WIFEXITED(status) || WEXITSTATUS(status) != 7) {
		printf("FAIL: status %x\n", status);
		return 1;
	}
	puts("PASS");
	return 0;
}
