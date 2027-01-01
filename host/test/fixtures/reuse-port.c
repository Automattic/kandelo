/*
 * Four server processes that each open the same TCP port with SO_REUSEPORT, as
 * nginx's `reuseport` and Go's net.ListenConfig servers do, and a client that
 * connects to it. Also: the option set after bind, and sharing without it.
 */
#include <arpa/inet.h>
#include <errno.h>
#include <netinet/in.h>
#include <poll.h>
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/wait.h>
#include <unistd.h>

enum { SERVERS = 4, CONNECTIONS = 80 };

static int serve(int option, int *port)
{
	struct sockaddr_in name = {.sin_family = AF_INET, .sin_port = htons(*port),
		.sin_addr.s_addr = htonl(INADDR_LOOPBACK)};
	socklen_t length = sizeof name;
	int one = 1, fd = socket(AF_INET, SOCK_STREAM, 0);
	if (option) setsockopt(fd, SOL_SOCKET, option, &one, sizeof one);
	if (bind(fd, (struct sockaddr *)&name, sizeof name) || listen(fd, CONNECTIONS)) {
		int error = errno;
		close(fd);
		errno = error;
		return -1;
	}
	getsockname(fd, (struct sockaddr *)&name, &length);
	*port = ntohs(name.sin_port);
	return fd;
}

int main(void)
{
	int port = 0, ready[2], counts[2], one = 1;
	pipe(ready);
	pipe(counts);

	int first = serve(0, &port);
	printf("without the option: %s\n", serve(SO_REUSEPORT, &port) < 0 ? strerror(errno) : "shared");
	setsockopt(first, SOL_SOCKET, SO_REUSEPORT, &one, sizeof one);
	printf("SO_REUSEADDR: %s\n", serve(SO_REUSEADDR, &port) < 0 ? strerror(errno) : "shared");

	for (int i = 0; i < SERVERS; i++) {
		if (fork()) continue;
		close(first);
		close(counts[0]);
		int fd = serve(SO_REUSEPORT, &port), count = 0;
		if (fd < 0) perror("server");
		write(ready[1], "", 1);
		struct pollfd waiting = {.fd = fd, .events = POLLIN};
		/* A second without a client means that it has finished. */
		while (poll(&waiting, 1, 1000) > 0) {
			int client = accept(fd, 0, 0);
			write(client, "", 1);
			close(client);
			count++;
		}
		write(counts[1], &count, sizeof count);
		_exit(0);
	}
	char byte;
	for (int i = 0; i < SERVERS; i++) read(ready[0], &byte, 1);
	close(first);

	struct sockaddr_in name = {.sin_family = AF_INET, .sin_port = htons(port),
		.sin_addr.s_addr = htonl(INADDR_LOOPBACK)};
	int answered = 0;
	for (int i = 0; i < CONNECTIONS; i++) {
		int fd = socket(AF_INET, SOCK_STREAM, 0);
		if (!connect(fd, (struct sockaddr *)&name, sizeof name) && read(fd, &byte, 1) == 1) answered++;
		close(fd);
	}
	int total = 0, busy = 0;
	for (int i = 0; i < SERVERS; i++) {
		int count = 0;
		read(counts[0], &count, sizeof count);
		total += count;
		busy += count > 0;
	}
	while (wait(0) > 0);
	printf("%d answered, %d accepted, by %d processes\n", answered, total, busy);
	return 0;
}
