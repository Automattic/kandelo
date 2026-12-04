/* Keep the operation blocked through stop and continue, then let it finish. */
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <signal.h>
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define CHECK(condition) do { \
	if (!(condition)) { \
		fprintf(stderr, "line %d: %s failed (errno=%d: %s)\n", \
			__LINE__, #condition, errno, strerror(errno)); \
		return 1; \
	} \
} while (0)

enum operation { READ_PIPE, WRITE_PIPE, POLL_PIPE, READ_SOCKET, READ_TTY };

static void host_turn(void)
{
	/* Give the pending syscall or continued retry a turn before the peer
	 * makes the descriptor ready. The PTY host also observes waitpid. */
	struct timespec delay = { .tv_nsec = 200000000 };
	nanosleep(&delay, NULL);
}

static int fill_pipe(int fd)
{
	int flags = fcntl(fd, F_GETFL);
	CHECK(flags >= 0 && fcntl(fd, F_SETFL, flags | O_NONBLOCK) == 0);
	char block[4096] = {0};
	ssize_t count;
	do {
		count = write(fd, block, sizeof block);
	} while (count > 0);
	CHECK(count == -1 && errno == EAGAIN);
	/* An atomic block write may refuse space that a one-byte write can use. */
	do {
		count = write(fd, block, 1);
	} while (count == 1);
	CHECK(count == -1 && errno == EAGAIN);
	CHECK(fcntl(fd, F_SETFL, flags) == 0);
	return 0;
}

static int run_child(enum operation op, int fd, int ready)
{
	char byte = 'x';
	if (op == READ_TTY) {
		/* In this mode the data pipe is the foreground handoff. */
		CHECK(read(fd, &byte, 1) == 1);
		close(fd);
		fd = STDIN_FILENO;
	}
	if (op == WRITE_PIPE && fill_pipe(fd) != 0)
		return 1;
	CHECK(write(ready, &byte, 1) == 1);
	close(ready);

	switch (op) {
	case WRITE_PIPE:
		CHECK(write(fd, &byte, 1) == 1);
		break;
	case POLL_PIPE: {
		struct pollfd watched = { .fd = fd, .events = POLLIN };
		CHECK(poll(&watched, 1, -1) == 1);
		CHECK(watched.revents & (POLLIN | POLLHUP));
		break;
	}
	case READ_TTY:
		CHECK(read(fd, &byte, 1) == 1 && byte == 'A');
		break;
	case READ_SOCKET:
	case READ_PIPE:
		CHECK(read(fd, &byte, 1) == 0);
		break;
	}
	return 0;
}

int main(int argc, char **argv)
{
	CHECK(argc == 2);
	const char *mode = argv[1];
	int pty = strncmp(mode, "pty-", 4) == 0;
	enum operation op = READ_PIPE;
	if (strcmp(mode, "pty-tty") == 0)
		op = READ_TTY;
	else if (strcmp(mode, "kill-write") == 0 || strcmp(mode, "pty-write") == 0)
		op = WRITE_PIPE;
	else if (strcmp(mode, "kill-poll") == 0)
		op = POLL_PIPE;
	else if (strcmp(mode, "kill-socket") == 0)
		op = READ_SOCKET;
	else
		CHECK(strcmp(mode, "kill-stop") == 0 || strcmp(mode, "kill-tstp") == 0 ||
			strcmp(mode, "pty-susp") == 0);

	int data[2], ready[2];
	if (op == READ_SOCKET)
		CHECK(socketpair(AF_UNIX, SOCK_STREAM, 0, data) == 0);
	else
		CHECK(pipe(data) == 0);
	CHECK(pipe(ready) == 0);

	int child_end = op == WRITE_PIPE ? 1 : 0;
	int parent_end = 1 - child_end;
	pid_t child = fork();
	CHECK(child >= 0);
	if (child == 0) {
		if (pty)
			CHECK(setpgid(0, 0) == 0);
		close(data[parent_end]);
		close(ready[0]);
		return run_child(op, data[child_end], ready[1]);
	}

	close(data[child_end]);
	close(ready[1]);
	if (pty) {
		CHECK(setpgid(child, child) == 0);
		CHECK(tcsetpgrp(STDIN_FILENO, child) == 0);
	}
	char byte = 'x';
	if (op == READ_TTY) {
		CHECK(write(data[parent_end], &byte, 1) == 1);
		close(data[parent_end]);
	}
	CHECK(read(ready[0], &byte, 1) == 1);
	close(ready[0]);
	host_turn();

	int status;
	CHECK(waitpid(child, &status, WNOHANG) == 0);
	if (!pty) {
		int signal = strcmp(mode, "kill-tstp") == 0 ? SIGTSTP : SIGSTOP;
		CHECK(kill(child, signal) == 0);
	}
	CHECK(waitpid(child, &status, WUNTRACED) == child && WIFSTOPPED(status));
	host_turn();
	CHECK(kill(child, SIGCONT) == 0);
	host_turn();

	if (op == WRITE_PIPE) {
		CHECK(read(data[parent_end], &byte, 1) == 1);
	} else if (op == READ_TTY) {
		CHECK(puts("RESUME") >= 0 && fflush(stdout) == 0);
	} else {
		close(data[parent_end]);
	}
	CHECK(waitpid(child, &status, 0) == child);
	if (op == WRITE_PIPE)
		close(data[parent_end]);
	CHECK(WIFEXITED(status) && WEXITSTATUS(status) == 0);
	printf("pipe-stop-continue: PASS %s\n", mode);
	return 0;
}
