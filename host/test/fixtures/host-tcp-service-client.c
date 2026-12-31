/*
 * A guest TCP client for host TCP services (host/test/host-tcp-service.test.ts).
 *
 *   host-tcp-service-client ADDR PORT BYTES [bound-effective | from SOURCE]
 *
 * Connects to ADDR:PORT with a blocking connect(), sends BYTES bytes of a
 * repeating pattern, half-closes (SHUT_WR), then reads the reply to EOF while
 * waiting in poll(). Prints the local address, the reply's length and a
 * checksum, and whether the reply equals the pattern with ASCII letters
 * upper-cased (what the test's service answers). Exit 0 on success.
 * With BYTES 0 it requires connect() to fail with ECONNREFUSED.
 * bound-effective binds a source port and changes only effective IDs before
 * connect(), so the host's peer report can be compared with the guest's IDs.
 * from binds the address SOURCE, with a port of the system's choice.
 */
#include <arpa/inet.h>
#include <errno.h>
#include <netinet/in.h>
#include <poll.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <unistd.h>

static unsigned char pattern_at(size_t i) { return (unsigned char)("kandelo-host-service\n"[i % 21]); }

int main(int argc, char **argv) {
	int effective = argc == 5 && strcmp(argv[4], "bound-effective") == 0;
	int from = argc == 6 && strcmp(argv[4], "from") == 0;
	if (argc != 4 && !effective && !from) {
		fprintf(stderr, "usage: %s ADDR PORT BYTES [bound-effective | from SOURCE]\n", argv[0]);
		return 2;
	}
	size_t total = strtoul(argv[3], NULL, 10);
	struct sockaddr_in sa = { .sin_family = AF_INET, .sin_port = htons((unsigned short)atoi(argv[2])) };
	if (inet_pton(AF_INET, argv[1], &sa.sin_addr) != 1) { fprintf(stderr, "bad address\n"); return 2; }
	int fd = socket(AF_INET, SOCK_STREAM, 0);
	if (fd < 0) { perror("socket"); return 1; }
	if (from) {
		struct sockaddr_in source = { .sin_family = AF_INET };
		if (inet_pton(AF_INET, argv[5], &source.sin_addr) != 1) { fprintf(stderr, "bad source\n"); return 2; }
		if (bind(fd, (struct sockaddr *)&source, sizeof source) != 0) { perror("bind"); return 1; }
	}
	if (effective) {
		struct sockaddr_in source = { .sin_family = AF_INET, .sin_port = htons(31523) };
		if (bind(fd, (struct sockaddr *)&source, sizeof source) != 0) { perror("bind"); return 1; }
		if (setegid(2345) != 0 || seteuid(1234) != 0) { perror("set effective credentials"); return 1; }
	}
	if (connect(fd, (struct sockaddr *)&sa, sizeof sa) != 0) {
		int error = errno;
		close(fd);
		printf("connect: %s (%d)\n", strerror(error), error);
		return total == 0 && error == ECONNREFUSED ? 0 : 1;
	}
	if (total == 0) {
		close(fd);
		fprintf(stderr, "connect unexpectedly succeeded\n");
		return 1;
	}
	struct sockaddr_in local = {0};
	socklen_t len = sizeof local;
	char text[INET_ADDRSTRLEN] = "?";
	if (getsockname(fd, (struct sockaddr *)&local, &len) == 0) inet_ntop(AF_INET, &local.sin_addr, text, sizeof text);
	printf("local %s:%u\n", text, (unsigned)ntohs(local.sin_port));
	printf("peer %ld %u %u real %u %u\n", (long)getpid(),
		(unsigned)geteuid(), (unsigned)getegid(), (unsigned)getuid(), (unsigned)getgid());

	size_t sent = 0, received = 0;
	unsigned long sum = 0;
	int matches = 1, write_open = 1;
	unsigned char buf[8192];
	for (;;) {
		struct pollfd p = { .fd = fd, .events = POLLIN | (write_open ? POLLOUT : 0) };
		if (poll(&p, 1, -1) < 0) { if (errno == EINTR) continue; perror("poll"); return 1; }
		if (write_open && (p.revents & POLLOUT)) {
			size_t n = total - sent < sizeof buf ? total - sent : sizeof buf;
			for (size_t i = 0; i < n; i++) buf[i] = pattern_at(sent + i);
			ssize_t w = n ? write(fd, buf, n) : 0;
			if (w < 0 && errno != EAGAIN) { perror("write"); return 1; }
			if (w > 0) sent += (size_t)w;
			if (sent == total) { shutdown(fd, SHUT_WR); write_open = 0; }
		}
		if (p.revents & (POLLIN | POLLHUP | POLLERR)) {
			ssize_t r = read(fd, buf, sizeof buf);
			if (r < 0) { if (errno == EAGAIN || errno == EINTR) continue; perror("read"); return 1; }
			if (r == 0) break;
			for (ssize_t i = 0; i < r; i++) {
				unsigned char want = pattern_at(received + (size_t)i);
				if (want >= 'a' && want <= 'z') want -= 32;
				if (buf[i] != want) matches = 0;
				sum = (sum * 31 + buf[i]) % 1000000007UL;
			}
			received += (size_t)r;
		}
	}
	close(fd);
	printf("sent %zu received %zu sum %lu %s\n", sent, received, sum, matches && received == total ? "upper-cased" : "MISMATCH");
	return matches && received == total ? 0 : 1;
}
