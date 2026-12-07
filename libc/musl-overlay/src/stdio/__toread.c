/* Kandelo overlay of musl's __toread: the read pointers it resets no longer
 * describe buffered file bytes, so the buffered window is dropped. See
 * src/internal/kandelo_stdio_impl.h. */
#include "kandelo_stdio_impl.h"

int __toread(FILE *f)
{
	f->mode |= f->mode-1;
	if (f->wpos != f->wbase) f->write(f, 0, 0);
	f->wpos = f->wbase = f->wend = 0;
	if (f->flags & F_NORD) {
		f->flags |= F_ERR;
		return EOF;
	}
	f->flags &= ~F_KWIN;
	f->rpos = f->rend = f->buf + f->buf_size;
	return (f->flags & F_EOF) ? EOF : 0;
}

hidden void __toread_needs_stdio_exit()
{
	__stdio_exit_needed();
}
