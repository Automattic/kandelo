// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 Brandon Payton
//
// Stand in for a Linux program at Kandelo's pipelines, terminal and job
// control. The host service translates the linux-run protocol to the engine.

#define _GNU_SOURCE
#include "linux-run-protocol.h"
#include "linux-run-state.h"
#include "linux-run-agent.h"

#include <errno.h>
#include <fcntl.h>
#include <netinet/in.h>
#include <netinet/tcp.h>
#include <poll.h>
#include <pwd.h>
#include <spawn.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/socket.h>
#include <sys/wait.h>
#include <termios.h>
#include <unistd.h>

// Linux's generic signal numbers (arm64 uses them), the names on the wire,
// and this side's numbers.
static const struct sigmap {
	int linux_nr;
	const char *name;
	int local;
} sigs[] = {
	{1, "HUP", SIGHUP}, {2, "INT", SIGINT}, {3, "QUIT", SIGQUIT},
	{4, "ILL", SIGILL}, {5, "TRAP", SIGTRAP}, {6, "ABRT", SIGABRT},
	{7, "BUS", SIGBUS}, {8, "FPE", SIGFPE}, {9, "KILL", SIGKILL},
	{10, "USR1", SIGUSR1}, {11, "SEGV", SIGSEGV}, {12, "USR2", SIGUSR2},
	{13, "PIPE", SIGPIPE}, {14, "ALRM", SIGALRM}, {15, "TERM", SIGTERM},
	{17, "CHLD", SIGCHLD}, {18, "CONT", SIGCONT}, {19, "STOP", SIGSTOP},
	{20, "TSTP", SIGTSTP}, {21, "TTIN", SIGTTIN}, {22, "TTOU", SIGTTOU},
	{23, "URG", SIGURG}, {24, "XCPU", SIGXCPU}, {25, "XFSZ", SIGXFSZ},
	{26, "VTALRM", SIGVTALRM}, {27, "PROF", SIGPROF}, {28, "WINCH", SIGWINCH},
	{29, "IO", SIGIO}, {30, "PWR", SIGPWR}, {31, "SYS", SIGSYS},
};
#define NSIGS (sizeof sigs / sizeof sigs[0])

// Signals forwarded to the program (SIGWINCH, SIGTSTP and SIGCONT are
// handled specially).
static const int forwarded[] = {
	SIGHUP, SIGINT, SIGQUIT, SIGTERM, SIGUSR1, SIGUSR2, SIGALRM,
	SIGWINCH, SIGTSTP, SIGCONT,
};
#define NFORWARDED (sizeof forwarded / sizeof forwarded[0])

extern char **environ;

static int sock = -1;
static int relay_live;
static int relay_input_closed;
static int sigpipe_fds[2] = {-1, -1};
static int pty_mode;
static int terminal_fd = STDIN_FILENO;
static int version;
static int stop_pending;
static int raw_set;
static struct termios saved_termios;

static _Noreturn void die(const char *what)
{
	fprintf(stderr, "linux-run: %s: %s\n", what, strerror(errno));
	exit(127);
}

static void restore_terminal(void)
{
	if (raw_set) {
		tcsetattr(terminal_fd, TCSAFLUSH, &saved_termios);
		raw_set = 0;
	}
}

// Raw, as ssh makes it, except that the suspend character (^Z) still
// stops the foreground job: Kandelo's terminal sends this process SIGTSTP,
// which handle_signal() passes on to the program before stopping, so the
// Kandelo shell's job control sees the stop. ^C and ^\ stay bytes for the
// program's own terminal in the guest.
static void set_raw(void)
{
	struct termios t = saved_termios;
	cfmakeraw(&t);
	t.c_lflag |= ISIG;
	t.c_cc[VINTR] = _POSIX_VDISABLE;
	t.c_cc[VQUIT] = _POSIX_VDISABLE;
	if (tcsetattr(terminal_fd, TCSAFLUSH, &t) == 0)
		raw_set = 1;
}

static void write_all(int fd, const void *buf, size_t n)
{
	const uint8_t *p = buf;
	while (n) {
		ssize_t w = write(fd, p, n);
		if (w < 0) {
			if (errno == EINTR)
				continue;
			if (fd == sock && relay_live &&
			    (errno == EPIPE || errno == ECONNRESET || errno == ENOTCONN)) {
				// The host may already have sent EXIT and closed its
				// receiving side. Read the status before ending.
				relay_input_closed = 1;
				return;
			}
			die("write");
		}
		p += w;
		n -= (size_t)w;
	}
}

static uint32_t get_u32(const uint8_t *p)
{
	return (uint32_t)p[0] | (uint32_t)p[1] << 8 |
		(uint32_t)p[2] << 16 | (uint32_t)p[3] << 24;
}

static void send_frame(int type, const void *payload, size_t n)
{
	if (relay_input_closed)
		return;
	uint8_t h[LR_HEADER_BYTES] = {
		(uint8_t)type, 0, (uint8_t)n, (uint8_t)(n >> 8),
		(uint8_t)(n >> 16), (uint8_t)(n >> 24),
	};
	write_all(sock, h, sizeof h);
	if (n && !relay_input_closed)
		write_all(sock, payload, n);
}

// OPEN's payload, built up option by option.
static uint8_t *open_buf;
static size_t open_len, open_cap, open_count;

static void open_put(const void *p, size_t n)
{
	if (n > LR_MAX_FRAME_BYTES - open_len) {
		errno = E2BIG;
		die("OPEN request");
	}
	if (open_len + n > open_cap) {
		open_cap = (open_len + n) * 2 + 256;
		open_buf = realloc(open_buf, open_cap);
		if (!open_buf)
			die("realloc");
	}
	memcpy(open_buf + open_len, p, n);
	open_len += n;
}

static void open_opt(int tag, const char *value)
{
	size_t n = strlen(value);
	if (n > LR_MAX_FIELD_BYTES || ++open_count > LR_MAX_OPTIONS) {
		errno = E2BIG;
		die("OPEN options");
	}
	uint8_t h[3] = {(uint8_t)tag, (uint8_t)(n & 0xff), (uint8_t)(n >> 8)};
	open_put(h, 3);
	open_put(value, n);
}

static void put_u16(uint8_t *p, unsigned v)
{
	p[0] = v & 0xff;
	p[1] = (v >> 8) & 0xff;
}

static void window_size(uint8_t out[8])
{
	struct winsize ws = {.ws_row = 24, .ws_col = 80};
	if (pty_mode)
		ioctl(terminal_fd, TIOCGWINSZ, &ws);
	if (!ws.ws_row)
		ws.ws_row = 24;
	if (!ws.ws_col)
		ws.ws_col = 80;
	put_u16(out, ws.ws_row);
	put_u16(out + 2, ws.ws_col);
	put_u16(out + 4, ws.ws_xpixel);
	put_u16(out + 6, ws.ws_ypixel);
}

static void on_signal(int sig)
{
	int saved = errno;
	uint8_t b = (uint8_t)sig;
	(void)!write(sigpipe_fds[1], &b, 1);
	errno = saved;
}

static const struct sigmap *by_local(int sig)
{
	for (size_t i = 0; i < NSIGS; i++)
		if (sigs[i].local == sig)
			return &sigs[i];
	return NULL;
}

static const struct sigmap *by_linux(int nr)
{
	for (size_t i = 0; i < NSIGS; i++)
		if (sigs[i].linux_nr == nr)
			return &sigs[i];
	return NULL;
}

static void send_signal(const char *name)
{
	send_frame(LR_SIGNAL, name, strlen(name));
}

// Stop this process the way a default SIGTSTP would, after the program was
// told to stop; SIGCONT (from fg or bg) resumes it and is forwarded.
static void stop_self(void)
{
	restore_terminal();
	signal(SIGTSTP, SIG_DFL);
	raise(SIGTSTP);
	// Continued (the SIGCONT handler passes the continue on).
	struct sigaction sa = {.sa_handler = on_signal};
	sigaction(SIGTSTP, &sa, NULL);
	if (pty_mode) {
		set_raw();
		uint8_t ws[8];
		window_size(ws);
		send_frame(LR_RESIZE, ws, sizeof ws);
	}
}

static void handle_signal(int sig)
{
	if (sig == SIGWINCH) {
		if (pty_mode) {
			uint8_t ws[8];
			window_size(ws);
			send_frame(LR_RESIZE, ws, sizeof ws);
		}
		return;
	}
	if (sig == SIGTSTP) {
		// From ^Z on Kandelo's terminal, or kill -TSTP: stop the program,
		// then this process, so the Kandelo shell sees a stopped job.
		if (!stop_pending)
			send_signal("TSTP");
		if (version >= 2)
			stop_pending = 1;
		else
			stop_self();
		return;
	}
	if (sig == SIGCONT)
		stop_pending = 0;
	const struct sigmap *m = by_local(sig);
	if (m)
		send_signal(m->name);
}

static _Noreturn void finish(int how, int code)
{
	restore_terminal();
	if (how == 1) {
		const struct sigmap *m = by_linux(code);
		if (m && m->local != SIGSTOP && m->local != SIGCONT &&
		    m->local != SIGTSTP && m->local != SIGTTIN && m->local != SIGTTOU) {
			sigset_t all;
			sigfillset(&all);
			sigprocmask(SIG_UNBLOCK, &all, NULL);
			signal(m->local, SIG_DFL);
			raise(m->local);
		}
		_exit(128 + code);
	}
	_exit(code);
}

static void read_all(void *buffer, size_t length)
{
	uint8_t *p = buffer;
	while (length) {
		ssize_t n = read(sock, p, length);
		if (n < 0 && errno == EINTR)
			continue;
		if (n <= 0) {
			if (n == 0)
				errno = ECONNRESET;
			die("reading the Linux host service");
		}
		p += n;
		length -= (size_t)n;
	}
}

static int above_stdio(int fd)
{
	if (fd < 0 || fd > STDERR_FILENO)
		return fd;
	int moved = fcntl(fd, F_DUPFD_CLOEXEC, STDERR_FILENO + 1);
	int saved = errno;
	close(fd);
	errno = saved;
	return moved;
}

static _Noreturn void protocol_error(const char *message)
{
	fprintf(stderr, "linux-run: %s\n", message);
	exit(255);
}

static _Noreturn void service_error(const uint8_t *payload, size_t n)
{
	if (n < 4)
		protocol_error("invalid error response");
	fprintf(stderr, "linux-run: %.*s\n", (int)(n - 4), (const char *)payload + 4);
	exit(127);
}

static size_t read_frame(uint8_t *type, uint8_t payload[LR_MAX_DATA_BYTES])
{
	uint8_t header[LR_HEADER_BYTES];
	read_all(header, sizeof header);
	size_t size = get_u32(header + 2);
	if (header[1] || size > LR_MAX_DATA_BYTES)
		protocol_error("invalid response header");
	*type = header[0];
	read_all(payload, size);
	if (*type == LR_ERROR)
		service_error(payload, size);
	return size;
}

#define STRINGIFY_INNER(value) #value
#define STRINGIFY(value) STRINGIFY_INNER(value)

static void connect_service(void)
{
	static const char hello[] = "linux-run/" STRINGIFY(LR_VERSION) "\n";
	struct sockaddr_in address = {
		.sin_family = AF_INET,
		.sin_addr.s_addr = htonl(0xc0000201),
		.sin_port = htons(7022),
	};
	sock = above_stdio(socket(AF_INET, SOCK_STREAM | SOCK_CLOEXEC, 0));
	if (sock < 0)
		die("opening the Linux host service socket");
	if (connect(sock, (struct sockaddr *)&address, sizeof address) < 0)
		die("Linux host capability is unavailable");
	int one = 1;
	setsockopt(sock, IPPROTO_TCP, TCP_NODELAY, &one, sizeof one);
	write_all(sock, hello, sizeof hello - 1);
	char response[32];
	for (size_t i = 0; i < sizeof response; i++) {
		read_all(response + i, 1);
		if (response[i] != '\n')
			continue;
		if (i == sizeof hello - 2 && !memcmp(response, hello, i + 1)) {
			version = LR_VERSION;
			return;
		}
		if (i == 11 && (!memcmp(response, "linux-run/1\n", 12) ||
		    !memcmp(response, "linux-run/2\n", 12) ||
		    !memcmp(response, "linux-run/3\n", 12) || !memcmp(response, "linux-run/4\n", 12))) {
			version = response[10] - '0';
			return;
		}
		if (i == 5 && !memcmp(response, "error\n", 6)) {
			uint8_t type, payload[LR_MAX_DATA_BYTES];
			read_frame(&type, payload);
		}
		break;
	}
	protocol_error("no shared protocol version with the Linux host service");
}

static void control_request(int operation, const char *distro, FILE *output)
{
	uint8_t type, payload[LR_MAX_DATA_BYTES];
	connect_service();
	send_frame(operation, distro, distro ? strlen(distro) : 0);
	size_t length = read_frame(&type, payload);
	if (type != operation)
		protocol_error("unexpected response to control request");
	if (length && output)
		fprintf(output, "%.*s\n", (int)length, (const char *)payload);
	close(sock);
	sock = -1;
}

static int start_file_agent(const char *distro)
{
	int program_socket = sock;
	connect_service();
	send_frame(LR_AGENT_STATUS, distro, strlen(distro));
	uint8_t type, payload[LR_MAX_DATA_BYTES];
	size_t size = read_frame(&type, payload);
	close(sock);
	sock = program_socket;
	if (type != LR_AGENT_STATUS || size != 1 || payload[0] > 1)
		protocol_error("invalid Linux file-agent status");
	if (payload[0])
		return 0;

	posix_spawnattr_t attr;
	posix_spawn_file_actions_t actions;
	int error = posix_spawnattr_init(&attr);
	if (error)
		return error;
	error = posix_spawn_file_actions_init(&actions);
	if (!error) {
		error = posix_spawnattr_setflags(&attr, POSIX_SPAWN_SETSID);
		for (int fd = STDIN_FILENO; fd <= STDERR_FILENO && !error; fd++)
			error = posix_spawn_file_actions_addopen(&actions, fd, "/dev/null", O_RDWR, 0);
		if (!error) {
			char *const argv[] = {"linux-run", "--distro", (char *)distro, "--agent", NULL};
			pid_t child;
			error = posix_spawn(&child, "/usr/bin/linux-run", &actions, &attr, argv, environ);
		}
		posix_spawn_file_actions_destroy(&actions);
	}
	posix_spawnattr_destroy(&attr);
	return error;
}

static int launch_file_agent(const char *distro, const struct user_state *state)
{
	struct passwd *account = getpwuid(geteuid());
	if (!account || !account->pw_dir || account->pw_dir[0] != '/' || strchr(account->pw_dir, '\n'))
		return 127;
	char registration[LR_MAX_DATA_BYTES];
	int size = snprintf(registration, sizeof registration, "%s\n%s", distro, account->pw_dir);
	if (size < 0 || (size_t)size >= sizeof registration)
		return 127;
	for (size_t i = 0; i < state->shared_count; i++) {
		size_t left = sizeof registration - (size_t)size;
		int added = snprintf(registration + size, left, "\n%s", state->shares[i]);
		if (added < 0 || (size_t)added >= left)
			return 127;
		size += added;
	}
	connect_service();
	if (version < 3)
		return 127;
	send_frame(LR_AGENT_REGISTER, registration, (size_t)size);
	uint8_t type, payload[LR_MAX_DATA_BYTES];
	if (read_frame(&type, payload) || type != LR_AGENT_REGISTER)
		protocol_error("unexpected Linux file-agent response");
	return run_linux_file_agent(sock, account->pw_dir, distro);
}

static void get_consent(const struct user_state *state, const char *distro)
{
	if (state->consent == 1)
		return;
	if (state->consent == 0 || !isatty(STDIN_FILENO)) {
		fputs("linux-run: run linux-run --enable to allow Linux for this user\n", stderr);
		exit(127);
	}
	control_request(LR_STATUS, distro, stderr);
	if (version >= 5)
		fputs("Linux changes use disk space in your Kandelo home.\n", stderr);
	fputs("Enable Linux for this user? [y/N] ", stderr);
	fflush(stderr);
	char line[32];
	if (!fgets(line, sizeof line, stdin))
		exit(127);
	int accepted = !strcmp(line, "y\n") || !strcmp(line, "Y\n")
	    || !strcmp(line, "yes\n") || !strcmp(line, "YES\n");
	if (set_user_option(state, "enabled", accepted ? "1" : "0") < 0)
		die("saving consent");
	if (!accepted)
		exit(127);
}

static int stdio_kind(int fd)
{
	if (fcntl(fd, F_GETFD) < 0)
		return LR_STDIO_CLOSED;
	return isatty(fd) ? LR_STDIO_TERMINAL : LR_STDIO_PIPE;
}

static void install_signals(void)
{
	if (pipe(sigpipe_fds) != 0)
		die("pipe");
	for (size_t i = 0; i < 2; i++) {
		sigpipe_fds[i] = above_stdio(sigpipe_fds[i]);
		if (sigpipe_fds[i] < 0 || fcntl(sigpipe_fds[i], F_SETFL, O_NONBLOCK) < 0 ||
		    fcntl(sigpipe_fds[i], F_SETFD, FD_CLOEXEC) < 0)
			die("configuring the signal pipe");
	}
	struct sigaction sa = {.sa_handler = on_signal};
	sigemptyset(&sa.sa_mask);
	for (size_t i = 0; i < NFORWARDED; i++)
		sigaction(forwarded[i], &sa, NULL);
}

static void sync_commands(const char *distro)
{
	char *const argv[] = {"linux-run", "--distro", (char *)distro, "--internal-sync-commands", NULL};
	pid_t child;
	int status = posix_spawn(&child, "/usr/bin/linux-run", NULL, NULL, argv, environ);
	if (status) {
		fprintf(stderr, "linux-run: could not start command sync: %s\n", strerror(status));
		return;
	}
	while (waitpid(child, &status, 0) < 0 && errno == EINTR)
		;
}

static void usage(FILE *output)
{
	fputs("Usage: linux-run [--distro NAME] PROGRAM [ARG...]\n\n"
	      "Run a Linux program in this user's instance.\n\n"
	      "  --enable        save permission to start Linux\n"
	      "  --disable       revoke permission to start Linux\n"
	      "  --status        show availability, consent and running instances\n"
	      "  --list-distros  list the host's Linux images\n"
	      "  --shutdown     save changes and stop the selected Linux instance\n"
	      "  --distro NAME   select a Linux image\n"
	      "  --set-default NAME  select the default Linux image\n"
	      "  --sync-commands     refresh the Linux programs on PATH\n"
	      "  --help          display this help\n"
	      "  --version       print the version\n", output);
}

int main(int argc, char **argv)
{
	if (argc == 2 && !strcmp(argv[1], "--help")) {
		usage(stdout);
		return 0;
	}
	if (argc == 2 && !strcmp(argv[1], "--version")) {
		puts("linux-run (Kandelo linux-run) 0.1.0");
		return 0;
	}
	const char *distro = NULL;
	int wrapper = 0;
	int arg = 1;
	if (argc > 3 && !strcmp(argv[arg], "--distro")) {
		distro = argv[arg + 1];
		arg += 2;
	} else if (argc > 2 && !strncmp(argv[arg], "--wrapper=", 10)) {
		distro = argv[arg] + 10;
		wrapper = 1;
		arg++;
	}
	if (arg >= argc) {
		usage(stderr);
		return 2;
	}
	signal(SIGPIPE, SIG_IGN);
	struct user_state state = {0};
	if (load_user_state(&state) < 0)
		die("reading per-user configuration");
	const char *default_distro = *state.distro ? state.distro : "alpine";
	if (!distro) {
		const char *override = getenv("LINUX_RUN_DISTRO");
		distro = override && *override ? override : default_distro;
	}
	if (!valid_distro_name(distro)) {
		fputs("linux-run: invalid distro name\n", stderr);
		return 2;
	}
	const char *first = argv[arg];
	int remaining = argc - arg;
	if (!wrapper && remaining == 1 && (!strcmp(first, "--enable") || !strcmp(first, "--disable"))) {
		if (set_user_option(&state, "enabled", !strcmp(first, "--enable") ? "1" : "0") < 0)
			die("saving consent");
		free_user_state(&state);
		return 0;
	}
	if (!wrapper && remaining == 2 && !strcmp(first, "--set-default")) {
		const char *selected = argv[arg + 1];
		if (!valid_distro_name(selected)) {
			fputs("linux-run: invalid distro name\n", stderr);
			return 2;
		}
		control_request(LR_STATUS, selected, NULL);
		if (set_default_distro(&state, selected) < 0)
			die("saving the default distro");
		free_user_state(&state);
		return 0;
	}
	if (!wrapper && remaining == 1) {
		if (!strcmp(first, "--agent")) {
			int result = state.consent == 1 ? launch_file_agent(distro, &state) : 127;
			free_user_state(&state);
			return result;
		}
		if (!strcmp(first, "--status")) {
			printf("Linux consent: %s\n", state.consent < 0 ? "unset" : state.consent ? "enabled" : "disabled");
			fflush(stdout);
			control_request(LR_STATUS, distro, stdout);
			free_user_state(&state);
			return 0;
		}
		if (!strcmp(first, "--list-distros") || !strcmp(first, "--shutdown")) {
			int operation = !strcmp(first, "--shutdown") ? LR_SHUTDOWN : LR_LIST_DISTROS;
			control_request(operation, operation == LR_SHUTDOWN ? distro : NULL, stdout);
			free_user_state(&state);
			return 0;
		}
	}
	int sync = !wrapper && remaining == 1 &&
	    (!strcmp(first, "--sync-commands") || !strcmp(first, "--internal-sync-commands"));
	int automatic = sync && !strcmp(first, "--internal-sync-commands");
	if (!wrapper && !strcmp(argv[arg], "--") && ++arg == argc)
		return 2;
	get_consent(&state, distro);
	if (refresh_default_distro(&state) < 0 && isatty(STDERR_FILENO))
		fprintf(stderr, "linux-run: could not update PATH wrappers: %s\n", strerror(errno));
	int stdin_kind = stdio_kind(STDIN_FILENO);
	int stdout_kind = stdio_kind(STDOUT_FILENO);
	const int stderr_kind = stdio_kind(STDERR_FILENO);
	const char *force_pipes = getenv("LINUX_RUN_PIPES");
	atexit(restore_terminal);
	connect_service();
	if (version >= 3) {
		int error = start_file_agent(distro);
		if (error) {
			errno = error;
			die("starting the Linux file agent");
		}
	}
	int mixed_input = 0;
	if (!sync && (!force_pipes || strcmp(force_pipes, "1"))) {
		if (stdin_kind == LR_STDIO_TERMINAL &&
		    (stdout_kind == LR_STDIO_TERMINAL || (version >= 2 && stderr_kind == LR_STDIO_TERMINAL))) {
			pty_mode = tcgetattr(terminal_fd, &saved_termios) == 0;
		} else if (version >= 2 && stdout_kind == LR_STDIO_TERMINAL &&
		    stderr_kind == LR_STDIO_TERMINAL) {
			int tty = above_stdio(open("/dev/tty", O_RDWR | O_CLOEXEC));
			if (tty >= 0 && tcgetattr(tty, &saved_termios) == 0) {
				terminal_fd = tty;
				pty_mode = mixed_input = 1;
			} else if (tty >= 0) {
				close(tty);
			}
		}
	}
	install_signals();

	uint8_t head[11];
	window_size(head);
	head[8] = sync ? LR_STDIO_CLOSED :
	    !pty_mode && stdin_kind == LR_STDIO_TERMINAL ? LR_STDIO_PIPE : stdin_kind;
	head[9] = stdout_kind;
	head[10] = stderr_kind;
	open_put(head, sizeof head);
	if (pty_mode) {
		const char *term = getenv("TERM");
		open_opt(LR_OPT_TERM, term && *term ? term : "xterm-256color");
	}
	// Forward locale settings and leave Linux's own PATH, HOME and shell intact.
	for (char **entry = environ; *entry; entry++)
		if (!strncmp(*entry, "LANG=", 5) || !strncmp(*entry, "LC_", 3))
			open_opt(LR_OPT_ENV, *entry);
	if (sync) {
		open_opt(LR_OPT_ARG, "sh");
		open_opt(LR_OPT_ARG, "-c");
		open_opt(LR_OPT_ARG,
		    "set -f; IFS=:; set -- $PATH; unset IFS; set +f; "
		    "for dir do [ -n \"$dir\" ] || continue; "
		    "for f in \"$dir\"/*; do "
		    "[ -f \"$f\" ] && [ -x \"$f\" ] && printf '%s\\0' \"${f##*/}\"; done; done; :");
	} else {
		const char *program = argv[arg];
		if (wrapper) {
			const char *slash = strrchr(program, '/');
			if (slash)
				program = slash + 1;
		}
		open_opt(LR_OPT_ARG, program);
		for (int i = arg + 1; i < argc; i++)
			open_opt(LR_OPT_ARG, argv[i]);
		const char *cwd = getenv("LINUX_RUN_CWD");
		if (cwd && *cwd) {
			open_opt(LR_OPT_CWD, cwd);
		} else if (version >= 3) {
			char *local_cwd = getcwd(NULL, 0);
			if (!local_cwd)
				die("reading the Kandelo working directory");
			open_opt(LR_OPT_KANDELO_CWD, local_cwd);
			free(local_cwd);
		}
	}
	open_opt(LR_OPT_DISTRO, distro);
	send_frame(LR_OPEN, open_buf, open_len);
	relay_live = 1;
	free(open_buf);

	static uint8_t in[LR_MAX_DATA_BYTES + LR_HEADER_BYTES];
	size_t in_len = 0;
	int opened = 0;
	int stdin_open = !sync && stdin_kind != LR_STDIO_CLOSED;
	char stamp[128] = "";
	static char command_list[512 * 1024];
	size_t command_bytes = 0;
	int stdout_open = stdout_kind != LR_STDIO_CLOSED;
	int interactive = isatty(STDERR_FILENO);
	for (;;) {
		struct pollfd p[4] = {
			{.fd = sock, .events = POLLIN},
			{.fd = sigpipe_fds[0], .events = POLLIN},
			{.fd = opened && stdin_open && !relay_input_closed ? STDIN_FILENO : -1, .events = POLLIN},
			{.fd = opened && mixed_input && !relay_input_closed ? terminal_fd : -1, .events = POLLIN},
		};
		int pr = poll(p, sizeof p / sizeof p[0], -1);
		if (pr < 0) {
			if (errno == EINTR)
				continue;
			die("poll");
		}
		if (p[1].revents & POLLIN) {
			uint8_t s[64];
			ssize_t n;
			while ((n = read(sigpipe_fds[0], s, sizeof s)) > 0)
				for (ssize_t i = 0; i < n; i++)
					if (opened)
						handle_signal(s[i]);
					else if (s[i] != SIGWINCH && s[i] != SIGCONT)
						// Before the program exists, a signal ends us as it would have.
						finish(1, by_local(s[i]) ? by_local(s[i])->linux_nr : SIGTERM);
		}
		if (p[2].revents & (POLLIN | POLLHUP | POLLERR)) {
			uint8_t buf[4096];
			ssize_t n = read(STDIN_FILENO, buf, sizeof buf);
			if (n > 0)
				send_frame(LR_DATA, buf, (size_t)n);
			else if (n == 0 || (errno != EINTR && errno != EAGAIN)) {
				stdin_open = 0;
				if (!pty_mode || mixed_input)
					send_frame(LR_EOF, NULL, 0);
			}
		}
		if (p[3].revents & (POLLIN | POLLHUP | POLLERR)) {
			uint8_t buf[4096];
			ssize_t n = read(terminal_fd, buf, sizeof buf);
			if (n > 0)
				send_frame(LR_TTY_DATA, buf, (size_t)n);
			else if (n == 0 || (errno != EINTR && errno != EAGAIN))
				mixed_input = 0;
		}
		if (p[0].revents & (POLLIN | POLLHUP | POLLERR)) {
			ssize_t n = read(sock, in + in_len, sizeof in - in_len);
			if (n < 0 && errno == EINTR)
				continue;
			if (n <= 0) {
				restore_terminal();
				fprintf(stderr, "linux-run: the session ended without an exit status\n");
				_exit(255);
			}
			in_len += (size_t)n;
			size_t off = 0;
			while (in_len - off >= LR_HEADER_BYTES) {
				int type = in[off];
				size_t len = get_u32(in + off + 2);
				if (in[off + 1] || len > LR_MAX_DATA_BYTES)
					protocol_error("invalid response header");
				if (in_len - off < LR_HEADER_BYTES + len)
					break;
				const uint8_t *pl = in + off + LR_HEADER_BYTES;
				switch (type) {
				case LR_OPENED:
					opened = 1;
					if (len && len < sizeof stamp && !memchr(pl, '\0', len)) {
						memcpy(stamp, pl, len);
						stamp[len] = '\0';
					}
					if (!sync && *stamp && !wrappers_match(&state, distro, stamp))
						sync_commands(distro);
					if (pty_mode)
						set_raw();
					break;
				case LR_DATA:
				case LR_STDERR: {
					if (sync && type == LR_DATA) {
						if (len > sizeof command_list - command_bytes) {
							errno = E2BIG;
							die("reading the Linux command list");
						}
						memcpy(command_list + command_bytes, pl, len);
						command_bytes += len;
						break;
					}
					int fd = type == LR_DATA ? STDOUT_FILENO : STDERR_FILENO;
					if (fd == STDOUT_FILENO && !stdout_open)
						break;
					const uint8_t *q = pl;
					size_t left = len;
					while (left) {
						ssize_t w = write(fd, q, left);
						if (w < 0 && errno == EINTR)
							continue;
						if (w <= 0) {
							// The reader is gone: the program gets SIGPIPE.
							if (errno == EPIPE && fd == STDOUT_FILENO) {
								stdout_open = 0;
								send_signal("PIPE");
							}
							break;
						}
						q += w;
						left -= (size_t)w;
					}
					// Wait until the terminal took the bytes. Kandelo's Node
					// host handed pty output on after a later syscall
					// completed, so without this a screen that does not end
					// in a newline (vi's) stayed unseen while poll() blocked.
					if (pty_mode && isatty(fd))
						tcdrain(fd);
					break;
				}
				case LR_QUIESCED:
					if (version >= 2 && stop_pending) {
						stop_pending = 0;
						stop_self();
					}
					break;
				case LR_EXIT:
					if (len != 2 || pl[0] > 1)
						protocol_error("invalid exit response");
					if (sync && pl[0] == 0 && pl[1] == 0) {
						if (!*stamp)
							protocol_error("the Linux host does not provide an image identity");
						if ((!automatic || !wrappers_match(&state, distro, stamp)) &&
						    install_wrappers(&state, distro, stamp, command_list, command_bytes) < 0)
							die("installing Linux command wrappers");
					}
					finish(pl[0], pl[1]);
				case LR_ERROR:
					service_error(pl, len);
				case LR_PROGRESS:
					if (interactive)
						fprintf(stderr, "linux-run: %.*s\n", (int)len, (const char *)pl);
					break;
				default:
					protocol_error("unexpected response from the Linux host service");
				}
				off += LR_HEADER_BYTES + len;
			}
			memmove(in, in + off, in_len - off);
			in_len -= off;
		}
	}
}
