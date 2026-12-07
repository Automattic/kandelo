/* Kandelo overlay of musl's ungetc: a pushed-back byte overwrites the
 * buffer, so the buffered window no longer matches the file. See
 * src/internal/kandelo_stdio_impl.h. */
#include "kandelo_stdio_impl.h"

int ungetc(int c, FILE *f)
{
	if (c == EOF) return c;

	FLOCK(f);

	if (!f->rpos) __toread(f);
	if (!f->rpos || f->rpos <= f->buf - UNGET) {
		FUNLOCK(f);
		return EOF;
	}

	*--f->rpos = c;
	f->flags &= ~F_KWIN;
	f->flags &= ~F_EOF;

	FUNLOCK(f);
	return (unsigned char)c;
}
