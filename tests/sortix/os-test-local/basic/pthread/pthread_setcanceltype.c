/* Based on Sortix os-test basic/pthread/pthread_setcanceltype.c.
 * Use atomic loads for the CPU-only loop: the upstream arithmetic loop
 * shadows its result and can be optimized away. */

#include <pthread.h>
#include <sched.h>
#include <stdatomic.h>
#include <time.h>
#include <unistd.h>

#include "../basic.h"

enum { STARTING, SPINNING, FINISH };
static atomic_int phase = STARTING;

static void* start(void* ctx)
{
	(void) ctx;
	int old_state;
	if ( (errno = pthread_setcanceltype(PTHREAD_CANCEL_ASYNCHRONOUS, &old_state)) )
		err(1, "pthread_setcanceltype asynchronous");
	if ( old_state != PTHREAD_CANCEL_DEFERRED )
		errx(1, "initial thread cancel type was not deferred");
	atomic_store(&phase, SPINNING);
	while ( atomic_load(&phase) != FINISH )
		;
	return NULL;
}

int main(void)
{
	alarm(5);
	int old_state;
	if ( (errno = pthread_setcanceltype(PTHREAD_CANCEL_DEFERRED, &old_state)) )
		err(1, "pthread_setcanceltype deferred");
	if ( old_state != PTHREAD_CANCEL_DEFERRED )
		errx(1, "initial main cancel type was not deferred");
	pthread_t thread;
	if ( (errno = pthread_create(&thread, NULL, start, NULL)) )
		err(1, "pthread_create");
	while ( atomic_load(&phase) != SPINNING )
		sched_yield();
	if ( (errno = pthread_cancel(thread)) )
		err(1, "pthread_cancel");
	/* Allow delivery without a cancellation point, then release the worker
	 * so an implementation without preemption reports an ordinary failure. */
	struct timespec remaining = { .tv_nsec = 250000000 };
	while ( nanosleep(&remaining, &remaining) < 0 )
		if ( errno != EINTR )
			err(1, "nanosleep");
	atomic_store(&phase, FINISH);
	void* result;
	if ( (errno = pthread_join(thread, &result)) )
		err(1, "pthread_join");
	if ( result == NULL )
		errx(1, "CPU loop returned after asynchronous cancellation request");
	if ( result != PTHREAD_CANCELED )
		errx(1, "pthread_join() != PTHREAD_CANCELED");
	return 0;
}
