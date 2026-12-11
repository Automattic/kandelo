/* Kandelo overlay of musl's __stdio_read: grows the buffer of read-only
 * seekable streams and tracks the buffered window and file offset. See
 * src/internal/kandelo_stdio_impl.h for why Kandelo's read buffer differs
 * from musl's. */
#include "kandelo_stdio_impl.h"
#include <sys/uio.h>

size_t __stdio_read(FILE *f, unsigned char *buf, size_t len)
{
	if (f->flags & F_KGROW) __kandelo_stdio_grow(f);

	struct iovec iov[2] = {
		{ .iov_base = buf, .iov_len = len - !!f->buf_size },
		{ .iov_base = f->buf, .iov_len = f->buf_size }
	};
	ssize_t cnt;

	cnt = iov[0].iov_len ? syscall(SYS_readv, f->fd, iov, 2)
		: syscall(SYS_read, f->fd, iov[1].iov_base, iov[1].iov_len);
	if (cnt <= 0) {
		/* At end of file XBD 2.5.1 lets the application use another
		 * handle without fflush, so the cached offset may go stale.
		 * __toread already dropped the window. */
		f->flags = cnt ? f->flags | F_ERR : (f->flags & ~F_KOFF) | F_EOF;
		return 0;
	}
	if (f->flags & F_KOFF) f->off += cnt;
	if (cnt <= iov[0].iov_len) return cnt;
	cnt -= iov[0].iov_len;
	f->rpos = f->buf;
	f->rend = f->buf + cnt;
	__kandelo_stdio_refilled(f, cnt);
	if (f->buf_size) buf[len-1] = *f->rpos++;
	return len;
}
