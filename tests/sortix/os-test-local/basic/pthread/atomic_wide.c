/* Test atomics wider than any Wasm atomic instruction across threads. */

#include <pthread.h>
#include <stdatomic.h>
#include <stdint.h>

#include "../basic.h"

/* These atomics are deliberately wider than 8 bytes, the largest lock-free
 * Wasm atomic, so they use the libatomic calls. The 8-byte-aligned pair takes
 * the generic calls; the naturally aligned 128-bit counter takes the sized
 * ones. */
#pragma clang diagnostic ignored "-Watomic-alignment"

#define THREADS 4
#define ROUNDS 20000

struct pair {
	uint64_t low;
	uint64_t high;
};

_Static_assert(sizeof(struct pair) == 16, "a 16-byte atomic object");

static _Atomic struct pair shared;
static _Atomic unsigned __int128 counter;

static void* start(void* arg)
{
	(void) arg;
	for ( int i = 0; i < ROUNDS; i++ )
	{
		struct pair seen = atomic_load(&shared);
		struct pair next;
		do
		{
			if ( seen.low != seen.high )
				errx(1, "torn read: %llu != %llu",
				     (unsigned long long) seen.low,
				     (unsigned long long) seen.high);
			next.low = seen.low + 1;
			next.high = seen.high + 1;
		} while ( !atomic_compare_exchange_weak(&shared, &seen, next) );
		atomic_fetch_add(&counter, (unsigned __int128) 1 << 64 | 1);
	}
	return NULL;
}

int main(void)
{
	struct pair zero = { 0, 0 };
	atomic_store(&shared, zero);
	pthread_t threads[THREADS];
	for ( int i = 0; i < THREADS; i++ )
	{
		int errnum = pthread_create(&threads[i], NULL, start, NULL);
		if ( errnum )
		{
			errno = errnum;
			err(1, "pthread_create");
		}
	}
	for ( int i = 0; i < THREADS; i++ )
	{
		int errnum = pthread_join(threads[i], NULL);
		if ( errnum )
		{
			errno = errnum;
			err(1, "pthread_join");
		}
	}
	struct pair last = atomic_exchange(&shared, zero);
	if ( last.low != (uint64_t) THREADS * ROUNDS || last.high != last.low )
		errx(1, "lost updates: %llu, %llu",
		     (unsigned long long) last.low, (unsigned long long) last.high);
	unsigned __int128 total = atomic_load(&counter);
	if ( (uint64_t) total != (uint64_t) THREADS * ROUNDS ||
	     (uint64_t) (total >> 64) != (uint64_t) THREADS * ROUNDS )
		errx(1, "lost 128-bit increments");
	return 0;
}
