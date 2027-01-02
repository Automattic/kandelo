/* Kandelo: a cache of free slots for each thread, in front of mallocng.
 *
 * WHY: mallocng takes one lock for every allocation, so threads that
 * allocate a lot wait for each other. wasm-opt, which optimizes a program on
 * all processors, took as long on eight threads as on one, and seven times
 * the processor time. A thread now takes the lock once for several slots.
 *
 * To mallocng a slot in a cache is allocated. Its header is invalid, as in
 * mallocng's own free slots, so freeing it again still crashes, and so does
 * freeing a slot whose end was overwritten. A process without threads doesn't
 * use this.
 *
 * This is the end of malloc.c (scripts/build-musl.sh), and not a file of its
 * own. WHY: a program that never frees gets musl's simple malloc, unless the
 * linker takes this one. The functions that work on mallocng's memory, such as
 * aligned_alloc, need malloc.c, and must get this malloc with it. */
#include <stdlib.h>
#include "meta.h"
#include "pthread_impl.h"

/* Size classes with slots of up to 4 KiB, and how much of each to keep. A
 * thread keeps at most 192 KiB. */
#define CLASSES 24
#define CLASS_BYTES 8192
#define CLASS_SLOTS 128

hidden void *__malloc_shared(size_t);
hidden void __free_shared(void *);

/* In a slot of the cache, which has room for 12 bytes. */
struct cached {
	struct cached *next;
	uint32_t header;
};

struct cache {
	struct cached *slots[CLASSES];
	unsigned char count[CLASSES];
};

/* What a thread has in place of a cache after __malloc_thread_exit. */
static struct cache closed;

/* The cache of this thread, or 0 when it can have none. */
static struct cache *thread_cache(void)
{
	struct pthread *self = __pthread_self();
	struct cache *cache = self->malloc_cache;
	if (cache) return cache != &closed ? cache : 0;
	cache = __malloc_shared(sizeof *cache);
	if (!cache) return 0;
	memset(cache, 0, sizeof *cache);
	self->malloc_cache = cache;
	return cache;
}

static int class_slots(int sc)
{
	int slots = CLASS_BYTES / (UNIT*size_classes[sc]);
	return slots > CLASS_SLOTS ? CLASS_SLOTS : slots;
}

static void push(struct cache *cache, int sc, unsigned char *p)
{
	struct cached *slot = (void *)p;
	/* Count the whole slot as used, up to its end. The byte that marks the end
	 * of a smaller allocation can be among those overwritten here. */
	p[-3] &= 31;
	slot->header = *(uint32_t *)(p-IB);
	slot->next = cache->slots[sc];
	cache->slots[sc] = slot;
	cache->count[sc]++;
	/* As free() does. */
	p[-3] = 255;
	*(uint16_t *)(p-2) = 0;
}

static unsigned char *pop(struct cache *cache, int sc)
{
	struct cached *slot = cache->slots[sc];
	cache->slots[sc] = slot->next;
	cache->count[sc]--;
	unsigned char *p = (void *)slot;
	*(uint32_t *)(p-IB) = slot->header;
	return p;
}

/* Take several slots under one lock. Return the first, and keep the rest. */
static void *take(struct cache *cache, int sc, size_t n)
{
	int want = (class_slots(sc)+1)/2;
	uint32_t taken = 0;
	rdlock();
	struct meta *g = ctx.active[sc];
	if (g && g->last_idx) {
		uint32_t mask = g->avail_mask;
		for (; mask && want; want--) {
			taken |= mask & -mask;
			mask &= mask-1;
		}
		g->avail_mask = mask;
	}
	int ctr = ctx.mmap_counter;
	unlock();
	if (!taken) return __malloc_shared(n);
	void *p = enframe(g, a_ctz_32(taken), n, ctr);
	while (taken &= taken-1)
		push(cache, sc, enframe(g, a_ctz_32(taken), 0, ctr));
	return p;
}

void *malloc(size_t n)
{
	if (!MT || n > UNIT*size_classes[CLASSES-1]-IB) return __malloc_shared(n);
	struct cache *cache = thread_cache();
	if (!cache) return __malloc_shared(n);
	int sc = size_to_class(n);
	/* mallocng may have answered an earlier call from the next class. */
	if (!cache->slots[sc] && sc>=4 && sc!=6 && !(sc&1) && cache->slots[sc|1])
		sc |= 1;
	if (!cache->slots[sc]) return take(cache, sc, n);
	unsigned char *p = pop(cache, sc);
	struct meta *g = get_meta(p);
	int idx = get_slot_index(p);
	/* enframe() expects a slot as free() leaves it. */
	p[-3] = 255;
	*(uint16_t *)(p-2) = 0;
	return enframe(g, idx, n, 0);
}

static void give_back(struct cache *cache, int sc, int keep)
{
	while (cache->count[sc] > keep) __free_shared(pop(cache, sc));
}

void free(void *p)
{
	if (!p) return;
	if (!MT) {
		__free_shared(p);
		return;
	}
	struct meta *g = get_meta(p);
	int sc = g->sizeclass;
	struct cache *cache;
	/* A group of one slot goes back to the system when it is free. A header
	 * with a 32-bit offset doesn't fit in struct cached. */
	if (sc >= CLASSES || !g->last_idx || ((unsigned char *)p)[-4] || !(cache = thread_cache())) {
		__free_shared(p);
		return;
	}
	unsigned char *start = g->mem->storage + get_stride(g)*get_slot_index(p);
	get_nominal_size(p, start + get_stride(g) - IB);
	int slots = class_slots(sc);
	if (cache->count[sc] >= slots) give_back(cache, sc, slots/2);
	push(cache, sc, p);
}

/* pthread_exit calls this after the thread's last destructor. */
hidden void __malloc_thread_exit(void)
{
	struct pthread *self = __pthread_self();
	struct cache *cache = self->malloc_cache;
	self->malloc_cache = &closed;
	if (!cache || cache == &closed) return;
	for (int sc = 0; sc < CLASSES; sc++) give_back(cache, sc, 0);
	__free_shared(cache);
}
