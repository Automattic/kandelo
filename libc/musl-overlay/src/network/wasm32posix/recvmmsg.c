/*
 * Kandelo: recvmmsg() as a loop over recvmsg().
 *
 * Kandelo's kernel has no recvmmsg entry, so this receives one message at
 * a time, as FreeBSD's libc does. It follows Linux's recvmmsg() rather
 * than FreeBSD's where they differ, because musl's interface is Linux's:
 *
 * - Each recvmsg() blocks as the socket and flags say. MSG_WAITFORONE
 *   makes every receive after the first nonblocking.
 * - The timeout is checked after each message, so it does not bound the
 *   wait for the first one, as on Linux (FreeBSD polls for the first
 *   message with it instead). On success the time left is written back.
 * - An error before any message is returned as -1 with errno set. An
 *   error after at least one message ends the call with the count so far;
 *   unlike Linux, a socket error is not kept for the next call, but the
 *   next receive reports it again if it persists.
 * - Out-of-band data ends the call after its message.
 */
#define _GNU_SOURCE
#include <sys/socket.h>
#include <errno.h>
#include <limits.h>
#include <time.h>

static int expired(const struct timespec *end, struct timespec *left)
{
	struct timespec now;
	clock_gettime(CLOCK_MONOTONIC, &now);
	left->tv_sec = end->tv_sec - now.tv_sec;
	left->tv_nsec = end->tv_nsec - now.tv_nsec;
	if (left->tv_nsec < 0) {
		left->tv_nsec += 1000000000;
		left->tv_sec--;
	}
	if (left->tv_sec < 0) {
		left->tv_sec = 0;
		left->tv_nsec = 0;
	}
	return !left->tv_sec && !left->tv_nsec;
}

int recvmmsg(int fd, struct mmsghdr *msgvec, unsigned int vlen, unsigned int flags, struct timespec *timeout)
{
	struct timespec end, left;
	unsigned int i;
	if (timeout) {
		if (timeout->tv_sec < 0 || (unsigned long)timeout->tv_nsec >= 1000000000) {
			errno = EINVAL;
			return -1;
		}
		clock_gettime(CLOCK_MONOTONIC, &end);
		end.tv_sec += timeout->tv_sec;
		end.tv_nsec += timeout->tv_nsec;
		if (end.tv_nsec >= 1000000000) {
			end.tv_nsec -= 1000000000;
			end.tv_sec++;
		}
	}
	/* Linux receives at most UIO_MAXIOV (IOV_MAX) messages per call. */
	if (vlen > IOV_MAX) vlen = IOV_MAX;
	/* MSG_WAITFORONE means nothing to recvmsg() itself. */
	int wait_for_one = flags & MSG_WAITFORONE;
	flags &= ~MSG_WAITFORONE;
	for (i=0; i<vlen; i++) {
		ssize_t r = recvmsg(fd, &msgvec[i].msg_hdr, flags);
		if (r < 0) {
			if (!i) return -1;
			break;
		}
		msgvec[i].msg_len = r;
		if (wait_for_one) flags |= MSG_DONTWAIT;
		if (timeout && expired(&end, &left)) {
			i++;
			break;
		}
		if (msgvec[i].msg_hdr.msg_flags & MSG_OOB) {
			i++;
			break;
		}
	}
	if (timeout && i) expired(&end, timeout);
	return i;
}
