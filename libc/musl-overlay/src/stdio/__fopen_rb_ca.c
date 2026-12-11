/* Kandelo overlay of musl's __fopen_rb_ca: libc's caller-allocated streams
 * (/etc/hosts, /etc/services lookups) own their buffer and are never closed
 * through fclose, so they never switch to an allocated read buffer. See
 * src/internal/kandelo_stdio_impl.h. The kernel applies O_CLOEXEC at open,
 * so musl's follow-up fcntl(F_SETFD, FD_CLOEXEC) is omitted. */
#include "kandelo_stdio_impl.h"
#include <fcntl.h>
#include <string.h>

FILE *__fopen_rb_ca(const char *filename, FILE *f, unsigned char *buf, size_t len)
{
	memset(f, 0, sizeof *f);

	f->fd = sys_open(filename, O_RDONLY|O_CLOEXEC);
	if (f->fd < 0) return 0;

	f->flags = F_NOWR | F_PERM | F_KNOBIG;
	f->buf = buf + UNGET;
	f->buf_size = len - UNGET;
	f->read = __stdio_read;
	f->seek = __stdio_seek;
	f->close = __stdio_close;
	f->lock = -1;

	return f;
}
