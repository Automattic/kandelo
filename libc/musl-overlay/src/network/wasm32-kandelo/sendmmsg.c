/*
 * Kandelo: sendmmsg() as a loop over sendmsg().
 *
 * musl issues SYS_sendmmsg on 32-bit targets and loops over sendmsg() on
 * 64-bit ones. Kandelo's kernel has no sendmmsg entry, so every target
 * loops, as FreeBSD's libc does. Each sendmsg() keeps its own blocking,
 * signal and cancellation behaviour, and the result follows Linux: the
 * number of messages sent, or -1 with errno set when the first one fails.
 * An error after at least one message ends the call with the count so far.
 */
#define _GNU_SOURCE
#include <sys/socket.h>
#include <limits.h>

int sendmmsg(int fd, struct mmsghdr *msgvec, unsigned int vlen, unsigned int flags)
{
	unsigned int i;
	/* Linux sends at most UIO_MAXIOV (IOV_MAX) messages per call. */
	if (vlen > IOV_MAX) vlen = IOV_MAX;
	if (!vlen) return 0;
	for (i=0; i<vlen; i++) {
		/* Linux caps one sendmsg() at INT_MAX bytes, so msg_len, an
		 * unsigned int, holds any result. */
		ssize_t r = sendmsg(fd, &msgvec[i].msg_hdr, flags);
		if (r < 0) break;
		msgvec[i].msg_len = r;
	}
	return i ? i : -1;
}
