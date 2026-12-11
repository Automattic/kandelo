/* Kandelo overlay of musl's setvbuf. F_SVB keeps a stream on the buffer
 * the application chose: the read-buffer policy never replaces it. Should
 * setvbuf replace a buffer the policy allocated (only possible when it is
 * called after I/O, which POSIX leaves undefined), flush the stream so that
 * no read pointer still points into that allocation and its unread bytes
 * are returned to the descriptor, then free it rather than letting fclose
 * free the caller's buffer. See src/internal/kandelo_stdio_impl.h. */
#include "kandelo_stdio_impl.h"

/* The behavior of this function is undefined except when it is the first
 * operation on the stream, so the presence or absence of locking is not
 * observable in a program whose behavior is defined. Thus no locking is
 * performed here. No allocation of buffers is performed, but a buffer
 * provided by the caller is used as long as it is suitably sized. */

int setvbuf(FILE *restrict f, char *restrict buf, int type, size_t size)
{
	f->lbf = EOF;

	if (type == _IONBF) {
		f->buf_size = 0;
	} else if (type == _IOLBF || type == _IOFBF) {
		if (buf && size >= UNGET) {
			if (f->flags & F_KBIG) {
				fflush(f);
				__kandelo_stdio_release(f);
			}
			f->buf = (void *)(buf + UNGET);
			f->buf_size = size - UNGET;
		}
		if (type == _IOLBF && f->buf_size)
			f->lbf = '\n';
	} else {
		return -1;
	}

	f->flags = (f->flags & ~(F_KWIN | F_KGROW)) | F_SVB;

	return 0;
}
