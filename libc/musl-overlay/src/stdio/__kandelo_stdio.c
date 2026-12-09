/* Kandelo read-buffer policy helpers. See src/internal/kandelo_stdio_impl.h
 * for the policy and why Kandelo's read buffer differs from musl's. */
#include "kandelo_stdio_impl.h"
#include <errno.h>
#include <stdlib.h>
#include <sys/stat.h>
#include <unistd.h>
#include "atomic.h"

/* Bytes held by allocated read buffers, attached to streams or kept in
 * spare[]. Never more than KANDELO_STDIO_READ_BUDGET. */
static volatile int held;

/* One released read buffer per size class, kept for the next stream that
 * grows into that class. mallocng returns a free group of these sizes to
 * the system, so without this a program that opens, reads and closes files
 * one after another would pay an mmap and a munmap syscall per file. */
static void *volatile spare[KANDELO_STDIO_CLASSES];

static int reserve(int n)
{
	int cur;
	do {
		cur = held;
		if (n > KANDELO_STDIO_READ_BUDGET - cur) return 0;
	} while (a_cas(&held, cur, cur + n) != cur);
	return 1;
}

/* fstat the descriptor and record whether it is a regular file. The query
 * is internal: a failure stays out of errno. */
static int classify(FILE *f, struct stat *st)
{
	int saved = errno;
	if (!__fstat(f->fd, st) && S_ISREG(st->st_mode)) {
		f->flags = (f->flags & ~F_KNREG) | F_KREG;
		return 1;
	}
	errno = saved;
	f->flags = (f->flags & ~F_KREG) | F_KNREG;
	return 0;
}

void __kandelo_stdio_release(FILE *f)
{
	int k = (f->flags & F_KCLS) >> F_KCLS_SHIFT;
	void *p = f->buf - UNGET;
	f->flags &= ~(F_KBIG | F_KCLS);
	if (!spare[k] && !a_cas_p(&spare[k], 0, p)) return;
	free(p);
	a_fetch_add(&held, -(int)__kandelo_stdio_alloc_size(k));
}

void __kandelo_stdio_grow(FILE *f)
{
	struct stat st;
	off_t rest;
	unsigned char *big;
	int k, saved = errno;

	f->flags &= ~F_KGROW;
	/* The budget is spent: refill BUFSIZ bytes as musl does and try again
	 * after a later full refill. Checking first keeps that retry free. */
	if (held > KANDELO_STDIO_READ_BUDGET - (int)__kandelo_stdio_alloc_size(0))
		return;

	/* Learn whether the descriptor is a regular file, and its size. */
	if (!classify(f, &st)) {
		f->flags |= F_KNOBIG;
		return;
	}
	/* The stream has read at least BUFSIZ bytes since the offset was last
	 * set, so at most st_size - BUFSIZ remain. If BUFSIZ refills finish
	 * them as quickly, keep the embedded buffer. */
	rest = st.st_size - BUFSIZ;
	if (rest <= BUFSIZ) {
		f->flags |= F_KNOBIG;
		return;
	}
	for (k = 0; k < KANDELO_STDIO_CLASSES - 1
		&& __kandelo_stdio_alloc_size(k) - UNGET < rest; k++);

	/* Take the right size, or the largest smaller one the budget allows. */
	for (;; k--) {
		big = spare[k];
		if (big && a_cas_p(&spare[k], big, 0) == big) break;
		if (reserve(__kandelo_stdio_alloc_size(k))) {
			big = malloc(__kandelo_stdio_alloc_size(k));
			if (big) break;
			a_fetch_add(&held, -(int)__kandelo_stdio_alloc_size(k));
			errno = saved;
			f->flags |= F_KNOBIG;
			return;
		}
		if (!k) return;
	}

	/* The caller only refills an empty buffer, so no buffered byte is
	 * lost; the embedded BUFSIZ buffer simply goes unused. */
	f->buf = big + UNGET;
	f->buf_size = __kandelo_stdio_alloc_size(k) - UNGET;
	f->rpos = f->rend = f->buf + f->buf_size;
	f->flags = (f->flags & ~(F_KWIN | F_KCLS)) | F_KBIG
		| ((unsigned)k << F_KCLS_SHIFT);
}

void __kandelo_stdio_reopened(FILE *f)
{
	f->buf_size = BUFSIZ;
	f->rpos = f->rend = 0;
	if (__kandelo_stdio_managed(f)) {
		struct stat st;
		if (classify(f, &st)) return;
	}
	f->flags |= F_KNOBIG;
}

void __kandelo_stdio_refilled(FILE *f, size_t cnt)
{
	if (!__kandelo_stdio_managed(f)) return;
	f->flags |= F_KWIN;
	if (cnt < f->buf_size || (f->flags & (F_SVB | F_KNOBIG))) return;
	if (f->flags & F_KBIG) {
		/* Sequential reading after a seek: double the request. */
		size_t cap = __kandelo_stdio_capacity(f);
		if (f->buf_size < cap)
			f->buf_size = f->buf_size * 2 > cap ? cap : f->buf_size * 2;
	} else {
		f->flags |= F_KGROW;
	}
}

int __kandelo_stdio_window_seek(FILE *f, off_t off, int whence)
{
	off_t end, base, cur;

	if (!(f->flags & F_KWIN) || !f->rend || f->wpos != f->wbase) return 0;
	if (!(f->flags & F_KOFF)) {
		/* One offset query replaces the seek and the refill. A failed
		 * query leaves errno alone; the real seek reports the error.
		 * Only a regular file keeps the window: a device may accept
		 * lseek without moving and return fresh bytes on the next
		 * read. A stream that has not grown learns its type here. */
		struct stat st;
		int saved = errno;
		off_t pos;
		if (!(f->flags & F_KREG) && ((f->flags & F_KNREG) || !classify(f, &st)))
			return 0;
		pos = __lseek(f->fd, 0, SEEK_CUR);
		if (pos < 0) {
			errno = saved;
			return 0;
		}
		f->off = pos;
		f->flags |= F_KOFF;
	}
	end = f->off;
	base = end - (f->rend - f->buf);
	if (whence == SEEK_CUR) {
		cur = end - (f->rend - f->rpos);
		if (off < base - cur || off > end - cur) return 0;
		off += cur;
	} else if (whence != SEEK_SET || off < base || off > end) {
		return 0;
	}
	f->rpos = f->buf + (off - base);
	f->flags &= ~F_EOF;
	return 1;
}

void __kandelo_stdio_seeked(FILE *f, off_t pos, int moved)
{
	if (!__kandelo_stdio_managed(f)) return;
	if (moved && (f->flags & F_KBIG)) {
		/* A seek outside the window ends a sequential run. Keep the
		 * request size for a short forward skip past the window; start
		 * small again anywhere else. */
		off_t end = (f->flags & F_KOFF) ? f->off : -1;
		size_t cap = __kandelo_stdio_capacity(f);
		if (end < 0 || pos < end || pos - end >= (off_t)f->buf_size)
			f->buf_size = cap < KANDELO_STDIO_SEEK_BUFSIZ
				? cap : KANDELO_STDIO_SEEK_BUFSIZ;
	}
	f->off = pos;
	/* XBD 2.5.1 lets the application use another handle without telling
	 * an unbuffered stream or one at end of file, so neither may keep a
	 * cached offset. Only a regular file keeps one: a program that asks
	 * for the offset once usually asks again, so learn the type now with
	 * one fstat rather than query the offset on every later call. */
	if (!(f->flags & (F_KREG | F_KNREG | F_EOF)) && f->buf_size) {
		struct stat st;
		classify(f, &st);
	}
	if ((f->flags & (F_KREG | F_EOF)) == F_KREG && f->buf_size)
		f->flags |= F_KOFF;
	else
		f->flags &= ~F_KOFF;
}
