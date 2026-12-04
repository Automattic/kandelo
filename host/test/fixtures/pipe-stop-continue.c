/* A call blocked on a pipe must survive stop and continue.
 *
 * kill-stop / kill-tstp / kill-write / kill-poll / kill-socket send the signal
 * with kill(). pty-susp / pty-write / pty-tty put the child in the foreground
 * group; the host writes the terminal suspend character (^Z). The blocked
 * call must then finish normally: a pipe read returns 0, a write returns 1,
 * poll reports the pipe, and a terminal read returns the byte written after
 * continue. A stop followed by continue must not fail the call with EINTR
 * or EBUSY.
 */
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

static int fail(const char *step)
{
	fprintf(stderr, "pipe-stop-continue: FAIL %s errno=%d (%s)\n",
		step, errno, strerror(errno));
	return 1;
}

static int io_fail(const char *what, ssize_t n)
{
	fprintf(stderr, "pipe-stop-continue: FAIL %s n=%zd errno=%d (%s)\n",
		what, n, errno, strerror(errno));
	return errno == EBUSY ? 16 : 2;
}

static int child_read(int fd)
{
	char byte;
	ssize_t n = read(fd, &byte, 1);
	if (n == 0)
		return 0;
	return io_fail("read", n);
}

/* A terminal read is satisfied by the host's byte, not by EOF. */
static int child_tty_read(int fd)
{
	char byte;
	ssize_t n = read(fd, &byte, 1);
	if (n == 1)
		return 0;
	return io_fail("tty-read", n);
}

/* The child writes one byte here once it is about to enter the blocked call.
 * The parent waits for that byte, then stops the child. */
static int tell_ready(int fd)
{
	char byte = 1;
	if (write(fd, &byte, 1) != 1)
		return fail("ready-write");
	return 0;
}

static int await_ready(int fd)
{
	char byte;
	if (read(fd, &byte, 1) != 1)
		return fail("ready-read");
	return 0;
}

/* Fill the pipe, say so, then block in one more write. The parent reads that
 * byte after continue, so the write must return 1. */
static int child_write(int fd, int ready)
{
	int flags = fcntl(fd, F_GETFL);
	char buf[4096];
	if (flags < 0)
		return fail("fcntl-get");
	if (fcntl(fd, F_SETFL, flags | O_NONBLOCK) < 0)
		return fail("fcntl-nonblock");
	memset(buf, 'x', sizeof buf);
	for (;;) {
		ssize_t n = write(fd, buf, sizeof buf);
		if (n < 0 && errno == EAGAIN)
			break;
		if (n <= 0)
			return io_fail("fill", n);
	}
	if (fcntl(fd, F_SETFL, flags) < 0)
		return fail("fcntl-block");
	if (tell_ready(ready) != 0)
		return 1;
	close(ready);
	ssize_t n = write(fd, buf, 1);
	if (n == 1)
		return 0;
	return io_fail("write", n);
}

static int child_poll(int fd)
{
	struct pollfd pfd = { .fd = fd, .events = POLLIN };
	int rc = poll(&pfd, 1, -1);
	if (rc > 0 && (pfd.revents & (POLLIN | POLLHUP)) != 0)
		return 0;
	fprintf(stderr, "pipe-stop-continue: FAIL poll rc=%d revents=%d errno=%d (%s)\n",
		rc, pfd.revents, errno, strerror(errno));
	return errno == EBUSY ? 16 : 2;
}

static int report(const char *mode, pid_t child)
{
	int status = 0;
	if (waitpid(child, &status, 0) != child)
		return fail("wait-exit");
	if (WIFEXITED(status) && WEXITSTATUS(status) == 0) {
		printf("pipe-stop-continue: PASS %s\n", mode);
		return 0;
	}
	fprintf(stderr, "pipe-stop-continue: FAIL %s status=%d\n", mode, status);
	return 4;
}

/* The host notices a stopped mailbox, and re-dispatches it after SIGCONT,
 * only once it gets a turn of its own. A kill that is continued inside the
 * same guest burst never gives it that turn, so the pause is the wait, not
 * a delay for the child. The second pause lets that re-dispatch land while
 * the writer is still open. */
static void host_turn(void)
{
	struct timespec delay = { .tv_nsec = 200000000 };
	nanosleep(&delay, NULL);
}

static int observed_stop(const char *mode, pid_t child)
{
	int status = 0;
	if (waitpid(child, &status, WUNTRACED) != child)
		return fail("wait-stop");
	if (!WIFSTOPPED(status)) {
		fprintf(stderr, "pipe-stop-continue: FAIL %s not-stopped status=%d\n",
			mode, status);
		return 3;
	}
	host_turn();
	return 0;
}

static int stop_and_continue(const char *mode, pid_t child, int sig)
{
	if (kill(child, sig) < 0)
		return fail("kill-stop");
	if (observed_stop(mode, child) != 0)
		return 1;
	if (kill(child, SIGCONT) < 0)
		return fail("kill-cont");
	host_turn();
	return 0;
}

int main(int argc, char **argv)
{
	const char *mode = argc > 1 ? argv[1] : "kill-stop";
	int writing = strcmp(mode, "kill-write") == 0 || strcmp(mode, "pty-write") == 0;
	int polling = strcmp(mode, "kill-poll") == 0;
	int socket = strcmp(mode, "kill-socket") == 0;
	int tty = strcmp(mode, "pty-tty") == 0;
	int pty = strcmp(mode, "pty-susp") == 0 || strcmp(mode, "pty-write") == 0 || tty;
	int sig = (strcmp(mode, "kill-tstp") == 0 || pty) ? SIGTSTP : SIGSTOP;
	int fds[2] = { -1, -1 };
	int ready[2];
	int go[2] = { -1, -1 };
	if (tty) {
		fds[0] = STDIN_FILENO;
	} else if (socket) {
		if (socketpair(AF_UNIX, SOCK_STREAM, 0, fds) < 0)
			return fail("socketpair");
	} else if (pipe(fds) < 0) {
		return fail("pipe");
	}
	if (pipe(ready) < 0)
		return fail("ready-pipe");
	/* The terminal reader must already be in the foreground group before it
	 * blocks in read(), or the read is a SIGTTIN instead of a blocked call. */
	if (tty && pipe(go) < 0)
		return fail("go-pipe");
	pid_t child = fork();
	if (child < 0)
		return fail("fork");
	if (child == 0) {
		if (pty && setpgid(0, 0) < 0)
			return fail("child-setpgid");
		close(ready[0]);
		if (tty) {
			char byte;
			close(go[1]);
			if (read(go[0], &byte, 1) != 1)
				return fail("go-read");
			close(go[0]);
			if (tell_ready(ready[1]) != 0)
				return 1;
			close(ready[1]);
			return child_tty_read(STDIN_FILENO);
		}
		if (go[0] >= 0) {
			close(go[0]);
			close(go[1]);
		}
		if (writing) {
			close(fds[0]);
			return child_write(fds[1], ready[1]);
		}
		close(fds[1]);
		if (tell_ready(ready[1]) != 0)
			return 1;
		close(ready[1]);
		return polling ? child_poll(fds[0]) : child_read(fds[0]);
	}
	close(ready[1]);
	if (pty) {
		if (setpgid(child, child) < 0)
			return fail("parent-setpgid");
		if (tcsetpgrp(STDIN_FILENO, child) < 0)
			return fail("tcsetpgrp");
	}
	if (tty) {
		char byte = 1;
		close(go[0]);
		if (write(go[1], &byte, 1) != 1)
			return fail("go-write");
		close(go[1]);
	} else if (writing) {
		close(fds[1]);
	} else {
		close(fds[0]);
	}
	if (await_ready(ready[0]) != 0)
		return 1;
	close(ready[0]);
	/* The ready byte is written just before the blocked call. This turn lets
	 * that call park before the stop. */
	host_turn();
	int status = 0;
	pid_t gone = waitpid(child, &status, WNOHANG);
	if (gone == child) {
		fprintf(stderr, "pipe-stop-continue: FAIL %s exited-before-stop status=%d\n",
			mode, status);
		return 1;
	}
	if (gone < 0)
		return fail("wait-noblock");
	if (pty) {
		if (printf("READY\n") < 0 || fflush(stdout) != 0)
			return fail("ready");
		if (observed_stop(mode, child) != 0)
			return 1;
		if (kill(child, SIGCONT) < 0)
			return fail("kill-cont");
		if (tcsetpgrp(STDIN_FILENO, child) < 0)
			return fail("tcsetpgrp-cont");
		host_turn();
		if (tty && (printf("RESUME\n") < 0 || fflush(stdout) != 0))
			return fail("resume");
	} else if (stop_and_continue(mode, child, sig) != 0) {
		return 1;
	}
	if (writing) {
		char byte;
		if (read(fds[0], &byte, 1) != 1)
			return fail("parent-read");
		close(fds[0]);
	} else if (tty) {
		/* The host writes the byte that satisfies the terminal read. */
		host_turn();
	} else {
		close(fds[1]);
	}
	return report(mode, child);
}
