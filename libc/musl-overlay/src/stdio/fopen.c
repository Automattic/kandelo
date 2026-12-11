/* Kandelo overlay of musl's fopen: the kernel applies O_CLOEXEC when it
 * creates the descriptor ("e" mode). musl follows the open with
 * fcntl(F_SETFD, FD_CLOEXEC) for pre-2.6.23 Linux kernels, and __fdopen sets
 * the flag again for an "e" mode; each is a wasted syscall round trip here.
 * Skip the first and hand __fdopen the mode without "e". fdopen() keeps
 * __fdopen's call, because its descriptor may lack the flag. Remove this
 * overlay if the kernel ever stops honoring O_CLOEXEC at open. */
#include "stdio_impl.h"
#include <fcntl.h>
#include <string.h>
#include <errno.h>

FILE *fopen(const char *restrict filename, const char *restrict mode)
{
	FILE *f;
	int fd;
	int flags;

	/* Check for valid initial mode character */
	if (!strchr("rwa", *mode)) {
		errno = EINVAL;
		return 0;
	}

	/* Compute the flags to pass to open() */
	flags = __fmodeflags(mode);

	fd = sys_open(filename, flags, 0666);
	if (fd < 0) return 0;

	/* The descriptor already has FD_CLOEXEC; an unusually long mode keeps
	 * the original string, which is correct but costs the extra call. */
	char fdmode[16];
	const char *fdopen_mode = mode;
	if (flags & O_CLOEXEC) {
		size_t n = 0;
		const char *p = mode;
		for (; *p && n < sizeof fdmode - 1; p++)
			if (*p != 'e') fdmode[n++] = *p;
		if (!*p) {
			fdmode[n] = 0;
			fdopen_mode = fdmode;
		}
	}

	f = __fdopen(fd, fdopen_mode);
	if (f) return f;

	__syscall(SYS_close, fd);
	return 0;
}
