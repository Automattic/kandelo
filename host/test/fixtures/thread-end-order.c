/* thread-end-order exec | reap | replaced: a thread that is gone before the
 * host reports its end. host/test/thread-end-order.test.ts chooses when. */
#include <pthread.h>
#include <stdio.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

static char **arguments;

static void *wait_forever(void *unused)
{
	pause();
	return unused;
}

/* Another thread's Worker is about to start when a byte comes. */
static void *exec_on_input(void *unused)
{
	char byte;
	if (read(0, &byte, 1) != 1) _exit(2);
	execv(arguments[0], (char *[]){ arguments[0], "replaced", 0 });
	_exit(3);
	return unused;
}

int main(int count, char **argv)
{
	pthread_t thread;
	arguments = argv;
	if (count != 2) return 1;
	if (!strcmp(argv[1], "replaced")) {
		puts("replaced");
		return 0;
	}
	if (!strcmp(argv[1], "exec")) {
		if (pthread_create(&thread, 0, exec_on_input, 0)) return 4;
		pthread_create(&thread, 0, wait_forever, 0);
		pause();
		return 5;
	}
	pid_t child = fork();
	if (child == 0) {
		if (pthread_create(&thread, 0, wait_forever, 0)) _exit(6);
		_exit(0);
	}
	int status;
	if (waitpid(child, &status, 0) != child || status) return 7;
	/* The child is reaped, which this thread tells the test. */
	if (pthread_create(&thread, 0, wait_forever, 0)) return 8;
	char byte;
	if (read(0, &byte, 1) != 1) return 9;
	puts("reaped");
	return 0;
}
