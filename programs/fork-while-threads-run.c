/*
 * A child has only the thread that forked. Whatever another thread was doing in
 * libc at that moment, the child must still be able to use libc: malloc() and
 * fopen() must not wait for a thread that does not exist there, and close()
 * not for its parent's asynchronous input.
 */
#include <aio.h>
#include <errno.h>
#include <pthread.h>
#include <sched.h>
#include <signal.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define FORKS 200
#define THREADS 2

static atomic_int running, stop;

static int use_libc(void)
{
	char *volatile memory = malloc(100);
	FILE *file = fopen("/dev/null", "w");
	if (!memory || !file) return 1;
	free(memory);
	return fclose(file);
}

static void *use_libc_always(void *unused)
{
	atomic_fetch_add(&running, 1);
	while (!atomic_load(&stop))
		if (use_libc()) return "failed";
	return 0;
}

static int while_threads_run(int (*test)(void))
{
	pthread_t threads[THREADS];
	atomic_store(&running, 0);
	atomic_store(&stop, 0);
	for (int i = 0; i < THREADS; i++)
		if (pthread_create(threads + i, 0, use_libc_always, 0)) return 0;
	while (atomic_load(&running) < THREADS) sched_yield();
	int right = test();
	atomic_store(&stop, 1);
	for (int i = 0; i < THREADS; i++) {
		void *failed;
		if (pthread_join(threads[i], &failed) || failed) right = 0;
	}
	return right;
}

/* A child that waits for ever must fail the test, not stop it. */
static int ended_well(pid_t child)
{
	int status;
	time_t end = time(0) + 10;
	pid_t got;
	while (!(got = waitpid(child, &status, WNOHANG))) {
		if (time(0) > end) {
			kill(child, SIGKILL);
			waitpid(child, &status, 0);
			puts("the child waits for ever");
			return 0;
		}
		sched_yield();
	}
	return got == child && WIFEXITED(status) && !WEXITSTATUS(status);
}

static int forks(void)
{
	for (int i = 0; i < FORKS; i++) {
		pid_t child = fork();
		if (!child) _exit(use_libc());
		if (child < 0 || !ended_well(child)) {
			printf("FAIL: fork %d\n", i);
			return 0;
		}
	}
	return 1;
}

/* A vfork child shares the locks with the threads of its parent. */
static int forks_of_vfork_child(void)
{
	for (int i = 0; i < FORKS / 4; i++) {
		volatile pid_t grandchild = -1;
		int status;
		pid_t child = vfork();
		if (!child) {
			grandchild = fork();
			if (!grandchild) _exit(use_libc());
			_exit(grandchild < 0 || waitpid(grandchild, &status, 0) != grandchild || status);
		}
		if (child < 0 || !ended_well(child)) {
			printf("FAIL: fork %d of a vfork child\n", i);
			return 0;
		}
	}
	return 1;
}

static int asynchronous_input(void)
{
	static char byte;
	int ends[2];
	struct aiocb request = {.aio_buf = &byte, .aio_nbytes = 1};
	const struct aiocb *requests[] = {&request};
	if (pipe(ends)) return 0;
	request.aio_fildes = ends[0];
	if (aio_read(&request)) return 0;
	pid_t child = fork();
	if (!child) _exit(close(ends[0]));
	int right = child > 0 && ended_well(child);
	if (write(ends[1], "x", 1) != 1) return 0;
	while (aio_error(&request) == EINPROGRESS) aio_suspend(requests, 1, 0);
	right = right && aio_return(&request) == 1 && byte == 'x';
	if (!right) puts("FAIL: asynchronous input");
	return right;
}

int main(void)
{
	setvbuf(stdout, 0, _IONBF, 0);
	if (!while_threads_run(forks)) return 1;
	if (!while_threads_run(forks_of_vfork_child)) return 2;
	if (!asynchronous_input()) return 3;
	puts("PASS");
	return 0;
}
