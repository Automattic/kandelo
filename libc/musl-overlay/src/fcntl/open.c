/* Kandelo overlay of musl's open: the kernel applies O_CLOEXEC when it
 * creates the descriptor, so musl's follow-up fcntl(F_SETFD, FD_CLOEXEC)
 * for pre-2.6.23 Linux kernels would only add a syscall round trip to every
 * close-on-exec open. Remove this overlay if the kernel ever stops honoring
 * O_CLOEXEC at open. */
#include <fcntl.h>
#include <stdarg.h>
#include "syscall.h"

int open(const char *filename, int flags, ...)
{
	mode_t mode = 0;

	if ((flags & O_CREAT) || (flags & O_TMPFILE) == O_TMPFILE) {
		va_list ap;
		va_start(ap, flags);
		mode = va_arg(ap, mode_t);
		va_end(ap);
	}

	int fd = __sys_open_cp(filename, flags, mode);

	return __syscall_ret(fd);
}
