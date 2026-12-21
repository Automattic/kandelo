/*
 * Send and receive several datagrams per call with sendmmsg() and
 * recvmmsg(), as on Linux, FreeBSD and NetBSD (macOS has neither):
 * per-message lengths, MSG_WAITFORONE, MSG_DONTWAIT on an empty queue, a
 * zero timeout, an invalid timeout, an empty vector, and a failure after
 * the first message, which ends the call with the count sent so far.
 */

#define _GNU_SOURCE
#include "udp.h"

#include <limits.h>
#include <time.h>

static void udp_pair(int* a, int* b)
{
	struct sockaddr_in sin;
	memset(&sin, 0, sizeof(sin));
	sin.sin_family = AF_INET;
	sin.sin_addr.s_addr = htobe32(INADDR_LOOPBACK);
	int fds[2];
	struct sockaddr_in addrs[2];
	for ( int i = 0; i < 2; i++ )
	{
		if ( (fds[i] = socket(AF_INET, SOCK_DGRAM, IPPROTO_UDP)) < 0 )
			err(1, "socket");
		if ( bind(fds[i], (const struct sockaddr*) &sin, sizeof(sin)) < 0 )
			err(1, "bind");
		socklen_t len = sizeof(addrs[i]);
		if ( getsockname(fds[i], (struct sockaddr*) &addrs[i], &len) < 0 )
			err(1, "getsockname");
	}
	for ( int i = 0; i < 2; i++ )
		if ( connect(fds[i], (const struct sockaddr*) &addrs[1 - i],
		             sizeof(addrs[1 - i])) < 0 )
			err(1, "connect");
	*a = fds[0];
	*b = fds[1];
}

int main(void)
{
	int tx, rx;
	udp_pair(&tx, &rx);

	/* Three datagrams in one call. */
	const char* words[3] = { "alpha", "be", "gamma!" };
	struct iovec tx_iov[3];
	struct mmsghdr tx_msgs[3];
	memset(tx_msgs, 0, sizeof(tx_msgs));
	for ( int i = 0; i < 3; i++ )
	{
		tx_iov[i].iov_base = (void*) words[i];
		tx_iov[i].iov_len = strlen(words[i]);
		tx_msgs[i].msg_hdr.msg_iov = &tx_iov[i];
		tx_msgs[i].msg_hdr.msg_iovlen = 1;
	}
	int sent = sendmmsg(tx, tx_msgs, 3, 0);
	if ( sent != 3 )
		err(1, "sendmmsg sent %d", sent);
	for ( int i = 0; i < 3; i++ )
		if ( tx_msgs[i].msg_len != strlen(words[i]) )
			errx(1, "sendmmsg msg_len[%d] = %u", i, tx_msgs[i].msg_len);
	usleep(50000);

	/* MSG_WAITFORONE returns the three without waiting for a fourth. */
	char bufs[4][16];
	struct iovec rx_iov[4];
	struct mmsghdr rx_msgs[4];
	memset(rx_msgs, 0, sizeof(rx_msgs));
	for ( int i = 0; i < 4; i++ )
	{
		rx_iov[i].iov_base = bufs[i];
		rx_iov[i].iov_len = sizeof(bufs[i]);
		rx_msgs[i].msg_hdr.msg_iov = &rx_iov[i];
		rx_msgs[i].msg_hdr.msg_iovlen = 1;
	}
	int received = recvmmsg(rx, rx_msgs, 4, MSG_WAITFORONE, NULL);
	if ( received != 3 )
		err(1, "recvmmsg MSG_WAITFORONE received %d", received);
	for ( int i = 0; i < 3; i++ )
		if ( rx_msgs[i].msg_len != strlen(words[i]) ||
		     memcmp(bufs[i], words[i], rx_msgs[i].msg_len) != 0 )
			errx(1, "recvmmsg message %d: %u bytes", i, rx_msgs[i].msg_len);

	/* An empty queue with MSG_DONTWAIT fails before any message. */
	errno = 0;
	if ( recvmmsg(rx, rx_msgs, 4, MSG_DONTWAIT, NULL) != -1 ||
	     (errno != EAGAIN && errno != EWOULDBLOCK) )
		err(1, "recvmmsg on an empty queue");

	/* A zero timeout ends the call after the first message, and the time
	   left, zero, is written back. */
	if ( sendmmsg(tx, tx_msgs, 2, 0) != 2 )
		err(1, "second sendmmsg");
	usleep(50000);
	struct timespec timeout = { .tv_sec = 0, .tv_nsec = 0 };
	received = recvmmsg(rx, rx_msgs, 4, 0, &timeout);
	if ( received != 1 )
		err(1, "recvmmsg with a zero timeout received %d", received);
	if ( timeout.tv_sec != 0 || timeout.tv_nsec != 0 )
		errx(1, "recvmmsg left %lld.%09ld s", (long long) timeout.tv_sec,
		     timeout.tv_nsec);
	if ( recvmmsg(rx, rx_msgs, 4, MSG_DONTWAIT, NULL) != 1 )
		err(1, "recvmmsg of the remaining message");

	/* An invalid timeout is EINVAL. */
	struct timespec invalid = { .tv_sec = 0, .tv_nsec = 1000000000 };
	errno = 0;
	if ( recvmmsg(rx, rx_msgs, 4, MSG_DONTWAIT, &invalid) != -1 ||
	     errno != EINVAL )
		err(1, "recvmmsg with tv_nsec 1000000000");

	/* An empty vector sends nothing. */
	if ( sendmmsg(tx, tx_msgs, 0, 0) != 0 )
		err(1, "sendmmsg of no messages");

	/* A message the socket refuses ends the call: first message refused
	   is -1 with errno, a later one returns the count so far. */
	struct iovec too_many[IOV_MAX + 1];
	for ( int i = 0; i < IOV_MAX + 1; i++ )
	{
		too_many[i].iov_base = (void*) words[0];
		too_many[i].iov_len = 1;
	}
	struct mmsghdr mixed[2];
	memset(mixed, 0, sizeof(mixed));
	mixed[0].msg_hdr.msg_iov = &tx_iov[0];
	mixed[0].msg_hdr.msg_iovlen = 1;
	mixed[1].msg_hdr.msg_iov = too_many;
	mixed[1].msg_hdr.msg_iovlen = IOV_MAX + 1;
	sent = sendmmsg(tx, mixed, 2, 0);
	if ( sent != 1 )
		err(1, "sendmmsg with a refused second message sent %d", sent);
	errno = 0;
	if ( sendmmsg(tx, &mixed[1], 1, 0) != -1 || errno != EMSGSIZE )
		err(1, "sendmmsg with a refused first message");
	usleep(50000);
	if ( recvmmsg(rx, rx_msgs, 4, MSG_DONTWAIT, NULL) != 1 ||
	     rx_msgs[0].msg_len != strlen(words[0]) )
		err(1, "recvmmsg after a partial sendmmsg");

	puts("ok");
	return 0;
}
