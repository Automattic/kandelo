/* Kandelo: bounded retention of mappings mallocng frees.
 *
 * Why: mallocng returns every freed group and every large (>= 128 KiB)
 * allocation to the kernel with munmap, and maps new ones with mmap. On a
 * native kernel each call costs about a microsecond. In Kandelo each is a
 * full syscall round trip through the kernel Worker (roughly 60-100 us in an
 * ordinary process and about 500 us in a memory-group process), and munmap
 * gives back only address space: an ordinary process's Wasm memory never
 * shrinks, so the freed pages stay committed and fork still copies them.
 * Programs that free and reallocate the same sizes, such as CPython
 * importing modules, pay both round trips again and again.
 *
 * Policy: when mallocng unmaps a private anonymous read/write mapping of at
 * most KANDELO_RETAIN_MAX_BYTES, keep it in a small per-process list
 * instead. When mallocng asks for a new mapping with the same number of
 * 64 KiB pages, hand back the most recently kept one after zeroing it, as a
 * fresh anonymous mapping would be. Nothing else changes: the kernel still
 * records the range as mapped, and mallocng's own bookkeeping is untouched.
 *
 * Bounds: at most KANDELO_RETAIN_SLOTS mappings and KANDELO_RETAIN_MAX_BYTES
 * bytes are kept per process. Keeping more unmaps the oldest. A failed mmap
 * releases everything kept and retries once, so retention never turns a
 * request that would have fit into ENOMEM. Kept pages are part of the
 * address space, so fork copies them, as it already copies unmapped pages
 * of an ordinary process.
 *
 * Remove this file, and the mmap/munmap redirection in glue.h, if anonymous
 * mmap and munmap stop needing a kernel round trip. See
 * docs/posix-status.md ("malloc").
 */
#include <stdint.h>
#include <string.h>
#include <sys/types.h>
#include <errno.h>
#include <sys/mman.h>
#include "lock.h"

#define KANDELO_RETAIN_SLOTS 16
#define KANDELO_RETAIN_MAX_BYTES (2UL << 20)
#define KANDELO_PAGE 65536UL

static struct { void *base; size_t pages; } kept[KANDELO_RETAIN_SLOTS];
static size_t kept_count, kept_bytes;
static volatile int retain_lock[1];

void *__mmap(void *, size_t, int, int, int, off_t);
int __munmap(void *, size_t);

static size_t wasm_pages(size_t len)
{
	return (len + KANDELO_PAGE - 1) / KANDELO_PAGE;
}

static void *take(size_t pages)
{
	void *p = 0;
	LOCK(retain_lock);
	for (size_t i = kept_count; i-- > 0;) {
		if (kept[i].pages != pages) continue;
		p = kept[i].base;
		kept_bytes -= pages * KANDELO_PAGE;
		kept_count--;
		memmove(kept + i, kept + i + 1, (kept_count - i) * sizeof *kept);
		break;
	}
	UNLOCK(retain_lock);
	return p;
}

/* Unmap everything kept. Used before retrying a failed mmap. */
static void release_all(void)
{
	for (;;) {
		void *base;
		size_t pages;
		LOCK(retain_lock);
		if (!kept_count) {
			UNLOCK(retain_lock);
			return;
		}
		kept_count--;
		base = kept[kept_count].base;
		pages = kept[kept_count].pages;
		kept_bytes -= pages * KANDELO_PAGE;
		UNLOCK(retain_lock);
		__munmap(base, pages * KANDELO_PAGE);
	}
}

hidden void *__malloc_mmap(void *addr, size_t len, int prot, int flags, int fd, off_t off)
{
	int cacheable = !addr && fd == -1 && !off && len
		&& prot == (PROT_READ|PROT_WRITE)
		&& flags == (MAP_PRIVATE|MAP_ANON);
	if (cacheable && len <= KANDELO_RETAIN_MAX_BYTES) {
		size_t pages = wasm_pages(len);
		void *p = take(pages);
		if (p) {
			/* A fresh anonymous mapping reads as zeros up to the end of
			 * its last page, and mallocng relies on that (calloc skips
			 * clearing single-slot groups and large allocations). This
			 * is the same fill the kernel performs on mmap.
			 *
			 * One page per fill: in a memory-group process, memory.fill
			 * becomes the vm_fill helper, which takes its fast path only
			 * when the range is one physically contiguous span. A Wasm
			 * page always is; a multi-page range in general is not, and
			 * filling it byte by byte took ~150 us for 320 KiB. */
			for (size_t i = 0; i < pages; i++)
				__builtin_memset((char *)p + i * KANDELO_PAGE, 0, KANDELO_PAGE);
			return p;
		}
	}
	void *p = __mmap(addr, len, prot, flags, fd, off);
	if (p == MAP_FAILED && cacheable) {
		int e = errno;
		release_all();
		errno = e;
		p = __mmap(addr, len, prot, flags, fd, off);
	}
	return p;
}

hidden int __malloc_munmap(void *base, size_t len)
{
	void *evict_base;
	size_t evict_pages;

	/* Keep only what fits the cap, and only page-aligned ranges: those
	 * are whole kernel mappings that can be handed back intact. */
	if (!len || len > KANDELO_RETAIN_MAX_BYTES
	    || ((uintptr_t)base & (KANDELO_PAGE - 1)))
		return __munmap(base, len);
	size_t pages = wasm_pages(len);
	size_t bytes = pages * KANDELO_PAGE;

	LOCK(retain_lock);
	/* Make room by dropping the oldest entry; at most one per insertion
	 * is needed except when a large range displaces several small ones,
	 * so loop, unmapping outside the lock. */
	while (kept_count == KANDELO_RETAIN_SLOTS
	       || kept_bytes + bytes > KANDELO_RETAIN_MAX_BYTES) {
		evict_base = kept[0].base;
		evict_pages = kept[0].pages;
		kept_count--;
		kept_bytes -= evict_pages * KANDELO_PAGE;
		memmove(kept, kept + 1, kept_count * sizeof *kept);
		UNLOCK(retain_lock);
		__munmap(evict_base, evict_pages * KANDELO_PAGE);
		LOCK(retain_lock);
	}
	kept[kept_count].base = base;
	kept[kept_count].pages = pages;
	kept_count++;
	kept_bytes += bytes;
	UNLOCK(retain_lock);
	return 0;
}

/* fork() takes the malloc lock first and then this one (glue.h), so the
 * child never inherits it held by a thread that does not exist there. */
hidden void __malloc_retain_atfork(int who)
{
	if (who < 0) LOCK(retain_lock);
	else if (who > 0) retain_lock[0] = 0;
	else UNLOCK(retain_lock);
}
