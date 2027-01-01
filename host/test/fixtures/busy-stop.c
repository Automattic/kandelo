/* Stop or end a child that computes and makes no call. */
#include <errno.h>
#include <poll.h>
#include <signal.h>
#include <stdio.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

#define CHECK(condition) do { \
	if (!(condition)) { \
		fprintf(stderr, "line %d: %s failed (errno=%d: %s)\n", \
			__LINE__, #condition, errno, strerror(errno)); \
		return 1; \
	} \
} while (0)

/* Longer than the parent needs to ask once how the child is. */
static void compute(unsigned long rounds)
{
	for (volatile unsigned long round = 0; round < rounds; round++) {}
}

static int run_child(int ready, int done, int forever)
{
	char byte = 'x';
	CHECK(write(ready, &byte, 1) == 1);
	do {
		compute(1000000000);
	} while (forever);
	CHECK(write(done, &byte, 1) == 1);
	return 0;
}

int main(int argc, char **argv)
{
	CHECK(argc == 2);
	const char *mode = argv[1];
	int pty = strncmp(mode, "pty-", 4) == 0;
	int ends = strstr(mode, "interrupt") != NULL;
	int ready[2], done[2];
	CHECK(pipe(ready) == 0 && pipe(done) == 0);
	pid_t child = fork();
	CHECK(child >= 0);
	if (child == 0) {
		if (pty)
			CHECK(setpgid(0, 0) == 0);
		return run_child(ready[1], done[1], ends);
	}
	if (pty) {
		CHECK(setpgid(child, child) == 0);
		CHECK(tcsetpgrp(STDIN_FILENO, child) == 0);
	}
	char byte;
	CHECK(read(ready[0], &byte, 1) == 1);

	int status;
	if (!pty) {
		CHECK(kill(child, SIGSTOP) == 0);
		/* It computes, and so has not stopped. */
		CHECK(waitpid(child, &status, WUNTRACED | WNOHANG) == 0);
	}
	/* The host types into the terminal when it sees this call. */
	CHECK(waitpid(child, &status, WUNTRACED) == child);
	if (ends) {
		CHECK(WIFSIGNALED(status) && WTERMSIG(status) == SIGINT);
	} else {
		CHECK(WIFSTOPPED(status) && WSTOPSIG(status) == (pty ? SIGTSTP : SIGSTOP));
		/* Its computation is over, and its next call waits. */
		struct pollfd nothing = { .fd = done[0], .events = POLLIN };
		CHECK(poll(&nothing, 1, 0) == 0);
		CHECK(kill(child, SIGCONT) == 0);
		CHECK(waitpid(child, &status, WCONTINUED) == child && WIFCONTINUED(status));
		CHECK(read(done[0], &byte, 1) == 1);
		CHECK(waitpid(child, &status, 0) == child);
		CHECK(WIFEXITED(status) && WEXITSTATUS(status) == 0);
	}
	printf("busy-stop: PASS %s\n", mode);
	return 0;
}
