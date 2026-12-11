#ifndef KANDELO_STDIO_IMPL_H
#define KANDELO_STDIO_IMPL_H

/* Kandelo read-buffer policy for musl stdio.
 *
 * Why Kandelo's buffer differs from musl's: musl reads a FILE through a
 * BUFSIZ (1 KiB) buffer and discards it on every fseek. On Linux a read(2)
 * costs well under a microsecond, so that is cheap. On Kandelo every guest
 * syscall is a round trip from the process worker to the kernel worker:
 * about 37-50 us for a 1 KiB read, plus roughly 0.6 us per additional KiB
 * transferred (Node and Chromium, 2026-12-06). A program that reads a file
 * through stdio a few bytes at a time therefore spends most of its time on
 * 1 KiB refills, and a parser that seeks often (stb_vorbis through
 * fseek/ftell) re-reads the same bytes after every seek. The census is in
 * docs/measurements/2026-12-06-stdio-read-buffer.md.
 *
 * Policy, for read-only streams backed by a file descriptor (F_NOWR set and
 * seek == __stdio_seek, which implies read == __stdio_read):
 *
 *  - A stream starts with musl's embedded BUFSIZ buffer. When a refill fills
 *    that buffer, the next refill first asks fstat what the descriptor is.
 *    Small files never pay for this: a file under BUFSIZ bytes never fills
 *    the buffer.
 *  - It grows only on a regular file. On a pipe, FIFO, terminal or device it
 *    keeps the 1 KiB buffer, so a process that exits after reading part of
 *    a shared pipe (stdin, for example) consumes no more unread input than
 *    upstream musl does, and a read of /dev/urandom asks for no more random
 *    bytes than musl would. On a regular file, exit() and fflush() return
 *    unread buffered bytes by seeking the descriptor back.
 *  - The new buffer is sized to the file. The stream has read at least
 *    BUFSIZ bytes, so at most st_size - BUFSIZ remain; it takes the smallest
 *    of the 3, 7, 15, 31 and 63 KiB buffers that holds them. A file with at
 *    most BUFSIZ bytes left keeps the 1 KiB buffer, which reads them in the
 *    same number of calls. Sizing to the file keeps the memory small for
 *    small files and keeps the refill from asking the kernel for far more
 *    than is left (each read costs more the more it asks for).
 *  - All allocated read buffers in a process together stay within
 *    KANDELO_STDIO_READ_BUDGET bytes. A stream that would exceed it keeps
 *    refilling BUFSIZ bytes, exactly as upstream musl does, and tries again
 *    after its next full refill, which costs no syscall. WebAssembly memory
 *    never shrinks, so the budget bounds what stdio buffering can ever add
 *    to a process, however many streams it holds open.
 *  - After a seek outside the buffered window, the next refill asks for
 *    KANDELO_STDIO_SEEK_BUFSIZ bytes, and each following refill that fills
 *    its request doubles the request up to the full buffer. A refill costs
 *    more the more it transfers, so random access stays near the cost of
 *    a 1 KiB refill while sequential reading reaches full-size refills.
 *    f->buf_size holds the current request size; the buffer's size class
 *    is kept in the F_KCLS flag bits.
 *  - On a regular file, the stream caches its descriptor's file offset in
 *    FILE.off, a field musl 1.2.5 declares and never uses, while F_KOFF is
 *    set. ftell answers from it, and an fseek that lands inside the
 *    buffered window only moves rpos, as glibc does for read-only streams.
 *    POSIX allows this (XBD 2.5.1): before another handle to the open file
 *    description becomes active, the application must fflush or fclose a
 *    buffered seekable read stream, and fflush drops the cache. The rules
 *    exempt an unbuffered stream and a stream at end of file, so neither
 *    keeps a cache: an unbuffered stream never sets F_KOFF, and a read that
 *    reaches end of file clears F_KOFF and the window. A program that moves
 *    the shared offset through another handle outside those rules (a fork
 *    child that reads the shared descriptor while the parent keeps reading
 *    through stdio, for example) leaves the cache stale, as glibc's would
 *    be.
 *  - Only a regular file gets the window or the cache. The stream learns
 *    the type from the fstat it makes before growing, or with one fstat at
 *    its first offset query or in-window fseek if it has not grown. A device whose lseek
 *    succeeds without moving (/dev/urandom, for example) therefore reads
 *    fresh bytes after an fseek back, as with upstream musl.
 *
 * None of this changes what programs see of the ABI: FILE is an incomplete
 * type to them, BUFSIZ stays 1024, setvbuf keeps its meaning, and side
 * modules carry no libc, so every FILE in a process is managed by the one
 * copy of this code linked into the executable. Read-write, append, memory
 * and cookie streams keep musl's behavior.
 */

#include "stdio_impl.h"

/* FILE.flags bits above musl's own (F_APP is 128). */
#define F_KOFF   0x100  /* f->off holds the descriptor's file offset */
#define F_KWIN   0x200  /* [buf, rend) holds the file bytes just before f->off */
#define F_KGROW  0x400  /* a refill filled the buffer: grow before the next */
#define F_KBIG   0x800  /* f->buf - UNGET is our allocation; free it on fclose */
#define F_KNOBIG 0x1000 /* never grow: caller-owned buffer, not a regular file, small file, or no memory */
#define F_KCLS_SHIFT 13
#define F_KCLS   (7u << F_KCLS_SHIFT) /* size class of an F_KBIG buffer */
#define F_KREG   0x10000 /* fstat showed a regular file */
#define F_KNREG  0x20000 /* fstat showed something else, or failed */

/* Allocated buffer sizes, for size classes k = 0..4: the largest multiple
 * of BUFSIZ that, with the UNGET bytes before it, fits a mallocng slot of
 * (4 KiB << k) - 16 bytes, which keeps a 4-byte header: 3, 7, 15, 31 and
 * 63 KiB. A request just over a mallocng class goes to the next class, 14%
 * larger; that is where a 64 KiB buffer would land. Whole multiples of
 * BUFSIZ keep refills as aligned in the file as musl's: a stream reading
 * power-of-two records of up to BUFSIZ bytes from offset 0 never has one
 * straddle two refills, so a seek back to its start stays in the buffer.
 * The largest
 * is the full refill size: 64 KiB refills cost about 1.2 us per KiB
 * against 37-50 us per KiB for 1 KiB refills; 128 KiB saves little more
 * (about 0.9 us per KiB) and doubles the memory held by each open
 * stream. */
#define KANDELO_STDIO_CLASSES 5

static inline size_t __kandelo_stdio_alloc_size(int k)
{
	return ((((size_t)4096 << k) - 20 - UNGET) & -(size_t)BUFSIZ) + UNGET;
}

/* Most bytes all allocated read buffers in a process may hold at once,
 * counting released buffers kept for reuse: sixteen 63 KiB buffers. GNU
 * sort merges 16 files at once. */
#define KANDELO_STDIO_READ_BUDGET (1 << 20)

/* Bytes of file data the allocated buffer of an F_KBIG stream holds. */
static inline size_t __kandelo_stdio_capacity(FILE *f)
{
	return __kandelo_stdio_alloc_size((f->flags & F_KCLS) >> F_KCLS_SHIFT) - UNGET;
}

/* First refill after a seek outside the window: a 4 KiB read costs about
 * the same as a 1 KiB read, where a 64 KiB read costs about twice as much. */
#define KANDELO_STDIO_SEEK_BUFSIZ 4096

static inline int __kandelo_stdio_managed(FILE *f)
{
	return (f->flags & F_NOWR) && f->seek == __stdio_seek;
}

/* __stdio_read calls this before a refill while F_KGROW is set. */
hidden void __kandelo_stdio_grow(FILE *f);

/* Give up the allocated read buffer of an F_KBIG stream. */
hidden void __kandelo_stdio_release(FILE *f);

/* freopen kept an allocated buffer for a new file: refill BUFSIZ bytes at a
 * time, and grow again only on a read-only stream of a regular file. */
hidden void __kandelo_stdio_reopened(FILE *f);

/* After a refill of cnt bytes into the buffer: mark the window and decide
 * whether the next refill grows. */
hidden void __kandelo_stdio_refilled(FILE *f, size_t cnt);

/* fseek fast path: returns 1 after moving rpos inside the buffered window,
 * 0 when the caller must perform a real seek. */
hidden int __kandelo_stdio_window_seek(FILE *f, off_t off, int whence);

/* After a successful real seek to pos (fseek) or offset query (ftell).
 * Caches pos only on a buffered regular-file stream that is not at end of
 * file. */
hidden void __kandelo_stdio_seeked(FILE *f, off_t pos, int moved);

#endif
