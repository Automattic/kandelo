/*
 * IPv4 IP_PKTINFO on loopback UDP, as on Linux: recvmsg() reports each
 * datagram's destination, local address and incoming interface once the
 * socket enables IP_PKTINFO, truncates the record with MSG_CTRUNC when the
 * control buffer is too small, and sendmsg() takes an in_pktinfo that sets
 * the datagram's source address. FreeBSD and OpenBSD spell these
 * IP_RECVDSTADDR and IP_SENDSRCADDR, and macOS's IP_PKTINFO differs in its
 * errors; this test checks Linux's semantics, so it only prints ok elsewhere.
 */

#define _GNU_SOURCE
#include "udp.h"

#if defined(IP_PKTINFO) && !defined(__APPLE__)

static struct sockaddr_in loopback(unsigned last, in_port_t port)
{
	struct sockaddr_in sin;
	memset(&sin, 0, sizeof(sin));
	sin.sin_family = AF_INET;
	sin.sin_addr.s_addr = htobe32(0x7f000000 | last);
	sin.sin_port = port;
	return sin;
}

static void send_with_source(int fd, const struct sockaddr_in* to,
                             in_addr_t source, int ifindex, int expect_errno)
{
	char payload = 'x';
	struct iovec iov = { .iov_base = &payload, .iov_len = 1 };
	union {
		struct cmsghdr header;
		char bytes[CMSG_SPACE(sizeof(struct in_pktinfo))];
	} control;
	memset(&control, 0, sizeof(control));
	struct msghdr msg;
	memset(&msg, 0, sizeof(msg));
	msg.msg_name = (void*) to;
	msg.msg_namelen = sizeof(*to);
	msg.msg_iov = &iov;
	msg.msg_iovlen = 1;
	msg.msg_control = control.bytes;
	msg.msg_controllen = sizeof(control.bytes);
	struct cmsghdr* cmsg = CMSG_FIRSTHDR(&msg);
	cmsg->cmsg_level = IPPROTO_IP;
	cmsg->cmsg_type = IP_PKTINFO;
	cmsg->cmsg_len = CMSG_LEN(sizeof(struct in_pktinfo));
	struct in_pktinfo info;
	memset(&info, 0, sizeof(info));
	info.ipi_ifindex = ifindex;
	info.ipi_spec_dst.s_addr = source;
	memcpy(CMSG_DATA(cmsg), &info, sizeof(info));
	ssize_t sent = sendmsg(fd, &msg, 0);
	if ( expect_errno )
	{
		if ( sent >= 0 )
			errx(1, "sendmsg with ipi_spec_dst %08x ifindex %d succeeded",
			     (unsigned) be32toh(source), ifindex);
		if ( errno != expect_errno )
			err(1, "sendmsg with ipi_spec_dst %08x ifindex %d",
			    (unsigned) be32toh(source), ifindex);
		return;
	}
	if ( sent != 1 )
		err(1, "sendmsg with ipi_spec_dst %08x", (unsigned) be32toh(source));
}

/* Receive one datagram; return its source and, if present, its in_pktinfo. */
static int receive(int fd, size_t control_len, struct sockaddr_in* from,
                   struct in_pktinfo* info, int* flags)
{
	char payload[8];
	struct iovec iov = { .iov_base = payload, .iov_len = sizeof(payload) };
	union {
		struct cmsghdr header;
		char bytes[CMSG_SPACE(sizeof(struct in_pktinfo))];
	} control;
	memset(&control, 0, sizeof(control));
	struct msghdr msg;
	memset(&msg, 0, sizeof(msg));
	msg.msg_name = from;
	msg.msg_namelen = sizeof(*from);
	msg.msg_iov = &iov;
	msg.msg_iovlen = 1;
	msg.msg_control = control.bytes;
	msg.msg_controllen = control_len;
	if ( recvmsg(fd, &msg, 0) < 0 )
		err(1, "recvmsg");
	*flags = msg.msg_flags;
	for ( struct cmsghdr* cmsg = CMSG_FIRSTHDR(&msg); cmsg;
	      cmsg = CMSG_NXTHDR(&msg, cmsg) )
	{
		if ( cmsg->cmsg_level != IPPROTO_IP || cmsg->cmsg_type != IP_PKTINFO )
			errx(1, "unexpected control message %d/%d",
			     cmsg->cmsg_level, cmsg->cmsg_type);
		if ( cmsg->cmsg_len < CMSG_LEN(sizeof(*info)) )
			return 0;
		memcpy(info, CMSG_DATA(cmsg), sizeof(*info));
		return 1;
	}
	return 0;
}

int main(void)
{
	int receiver = socket(AF_INET, SOCK_DGRAM, IPPROTO_UDP);
	int sender = socket(AF_INET, SOCK_DGRAM, IPPROTO_UDP);
	if ( receiver < 0 || sender < 0 )
		err(1, "socket");
	struct sockaddr_in any;
	memset(&any, 0, sizeof(any));
	any.sin_family = AF_INET;
	if ( bind(receiver, (const struct sockaddr*) &any, sizeof(any)) < 0 )
		err(1, "bind");
	socklen_t len = sizeof(any);
	if ( getsockname(receiver, (struct sockaddr*) &any, &len) < 0 )
		err(1, "getsockname");
	unsigned lo = if_nametoindex("lo");
	if ( !lo )
		err(1, "if_nametoindex lo");

	struct sockaddr_in from;
	struct in_pktinfo info;
	int flags;
	struct sockaddr_in to = loopback(1, any.sin_port);

	/* Off by default. */
	if ( sendto(sender, "a", 1, 0, (const struct sockaddr*) &to, sizeof(to)) != 1 )
		err(1, "sendto");
	if ( receive(receiver, CMSG_SPACE(sizeof(info)), &from, &info, &flags) )
		errx(1, "IP_PKTINFO reported before it was enabled");

	int one = 1;
	if ( setsockopt(receiver, IPPROTO_IP, IP_PKTINFO, &one, sizeof(one)) < 0 )
		err(1, "setsockopt IP_PKTINFO");
	int value = 0;
	len = sizeof(value);
	if ( getsockopt(receiver, IPPROTO_IP, IP_PKTINFO, &value, &len) < 0 || !value )
		errx(1, "getsockopt IP_PKTINFO did not read back enabled");

	/* Every 127/8 address is local; each datagram names its own. */
	for ( unsigned last = 1; last <= 2; last++ )
	{
		to = loopback(last, any.sin_port);
		if ( sendto(sender, "b", 1, 0, (const struct sockaddr*) &to, sizeof(to)) != 1 )
			err(1, "sendto");
		if ( !receive(receiver, CMSG_SPACE(sizeof(info)), &from, &info, &flags) )
			errx(1, "no IP_PKTINFO for 127.0.0.%u", last);
		if ( flags & MSG_CTRUNC )
			errx(1, "MSG_CTRUNC with room for in_pktinfo");
		if ( info.ipi_addr.s_addr != to.sin_addr.s_addr )
			errx(1, "ipi_addr %08x, expected 127.0.0.%u",
			     (unsigned) be32toh(info.ipi_addr.s_addr), last);
		if ( info.ipi_spec_dst.s_addr != to.sin_addr.s_addr )
			errx(1, "ipi_spec_dst %08x, expected 127.0.0.%u",
			     (unsigned) be32toh(info.ipi_spec_dst.s_addr), last);
		if ( (unsigned) info.ipi_ifindex != lo )
			errx(1, "ipi_ifindex %d, expected lo (%u)", info.ipi_ifindex, lo);
	}

	/* Room for the header alone truncates the record. */
	to = loopback(1, any.sin_port);
	if ( sendto(sender, "c", 1, 0, (const struct sockaddr*) &to, sizeof(to)) != 1 )
		err(1, "sendto");
	receive(receiver, CMSG_LEN(0), &from, &info, &flags);
	if ( !(flags & MSG_CTRUNC) )
		errx(1, "no MSG_CTRUNC without room for in_pktinfo");

	/* sendmsg's ipi_spec_dst chooses the source address. */
	send_with_source(sender, &to, htobe32(0x7f000003), 0, 0);
	receive(receiver, CMSG_SPACE(sizeof(info)), &from, &info, &flags);
	if ( from.sin_addr.s_addr != htobe32(0x7f000003) )
		errx(1, "source %08x, expected 127.0.0.3 from ipi_spec_dst",
		     (unsigned) be32toh(from.sin_addr.s_addr));
	send_with_source(sender, &to, 0, (int) lo, 0);
	receive(receiver, CMSG_SPACE(sizeof(info)), &from, &info, &flags);
	if ( (unsigned) info.ipi_ifindex != lo )
		errx(1, "ipi_ifindex %d after sending through lo", info.ipi_ifindex);

	/* A source the computer doesn't have, an interface it doesn't have, and a
	   loopback source for a datagram that would leave the computer. */
	send_with_source(sender, &to, htobe32(0xc0000201), 0, ENETUNREACH);
	send_with_source(sender, &to, 0, 9999, ENODEV);
	struct sockaddr_in away;
	memset(&away, 0, sizeof(away));
	away.sin_family = AF_INET;
	away.sin_addr.s_addr = htobe32(BLACKHOLE_HOST);
	away.sin_port = htobe16(BLACKHOLE_PORT);
	send_with_source(sender, &away, htobe32(0x7f000001), 0, EINVAL);

	close(sender);
	close(receiver);
	printf("ok\n");
	return 0;
}

#else

int main(void)
{
	printf("ok\n");
	return 0;
}

#endif
