/* Kandelo overlay of musl's fseek: a seek that lands inside the buffered
 * window of a read-only stream moves rpos instead of discarding the buffer.
 * See src/internal/kandelo_stdio_impl.h for the policy and its POSIX basis. */
#include "kandelo_stdio_impl.h"
#include <errno.h>

int __fseeko_unlocked(FILE *f, off_t off, int whence)
{
	off_t pos;

	/* Fail immediately for invalid whence argument. */
	if (whence != SEEK_CUR && whence != SEEK_SET && whence != SEEK_END) {
		errno = EINVAL;
		return -1;
	}

	/* Stay inside the buffered window when possible. Like the real seek,
	 * this clears EOF; ungetc and fflush drop the window, so pushed-back
	 * bytes are never served from it. */
	if (__kandelo_stdio_window_seek(f, off, whence)) return 0;

	/* Adjust relative offset for unread data in buffer, if any. */
	if (whence == SEEK_CUR && f->rend) off -= f->rend - f->rpos;

	/* Flush write buffer, and report error on failure. */
	if (f->wpos != f->wbase) {
		f->write(f, 0, 0);
		if (!f->wpos) return -1;
	}

	/* Leave writing mode */
	f->wpos = f->wbase = f->wend = 0;

	/* Perform the underlying seek. */
	if ((pos = f->seek(f, off, whence)) < 0) return -1;

	/* If seek succeeded, file is seekable and we discard read buffer. */
	f->rpos = f->rend = 0;
	f->flags &= ~(F_EOF | F_KWIN);
	__kandelo_stdio_seeked(f, pos, 1);

	return 0;
}

int __fseeko(FILE *f, off_t off, int whence)
{
	int result;
	FLOCK(f);
	result = __fseeko_unlocked(f, off, whence);
	FUNLOCK(f);
	return result;
}

int fseek(FILE *f, long off, int whence)
{
	return __fseeko(f, off, whence);
}

weak_alias(__fseeko, fseeko);
