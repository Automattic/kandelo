/*
 * lookup_name.c — Wasm-POSIX override of musl's __lookup_name().
 *
 * Replaces the original which tries UDP DNS via __res_msend_rc().
 * Instead, delegates hostname resolution to the host via syscall #140
 * (SYS_getaddrinfo), which the kernel forwards to the host's network
 * backend (Node.js dns.lookup or browser synthetic IP).
 *
 * Resolution pipeline:
 *   1. NULL/empty name or localhost → local IPv4 and IPv6 addresses
 *   2. Numeric IP literal → __lookup_ipliteral() (no syscall)
 *   3. Hostname → syscall(SYS_getaddrinfo, name, result_buf) → 4 bytes IPv4
 */

#include <sys/socket.h>
#include <netinet/in.h>
#include <netdb.h>
#include <string.h>
#include <errno.h>
#include "lookup.h"
#include "syscall.h"

static int local_addresses(struct address buf[static 2], int family, int flags)
{
	int count = 0;
	if (flags & AI_PASSIVE) {
		if (family != AF_INET6)
			buf[count++] = (struct address){ .family = AF_INET };
		if (family != AF_INET)
			buf[count++] = (struct address){ .family = AF_INET6 };
	} else {
		if (family != AF_INET6)
			buf[count++] = (struct address){ .family = AF_INET, .addr = { 127, 0, 0, 1 } };
		if (family != AF_INET)
			buf[count++] = (struct address){ .family = AF_INET6, .addr = { [15] = 1 } };
	}
	return count;
}

int __lookup_name(struct address buf[static MAXADDRS], char canon[static 256],
                  const char *name, int family, int flags)
{
	*canon = 0;

	if (!name || !*name) return local_addresses(buf, family, flags);

	/* A named loopback does not use a wildcard, even with AI_PASSIVE. */
	if (!strcmp(name, "localhost")) {
		memcpy(canon, "localhost", sizeof "localhost");
		return local_addresses(buf, family, 0);
	}

	/* Numeric IP literal */
	int r = __lookup_ipliteral(buf, name, family);
	if (r) return r; /* 1 = success, positive EAI_* = error, 0 = not literal */

	/* External hostname: delegate to the IPv4 host resolver. */
	if (family == AF_INET6) return EAI_FAMILY;

	unsigned char result[4];
	long ret = __syscall2(SYS_getaddrinfo, (long)name, (long)result);
	if (ret < 0) {
		/* Map kernel errno to EAI_* */
		long e = -ret;
		if (e == ENOENT) return EAI_NONAME;
		return EAI_FAIL;
	}
	if (ret < 4) return EAI_FAIL;

	buf[0].family = AF_INET;
	buf[0].scopeid = 0;
	memset(buf[0].addr, 0, 16);
	memcpy(buf[0].addr, result, 4);
	buf[0].sortkey = 0;

	/* Set canonical name to the input hostname */
	size_t namelen = strlen(name);
	if (namelen >= 256) namelen = 255;
	memcpy(canon, name, namelen);
	canon[namelen] = 0;

	return 1;
}
