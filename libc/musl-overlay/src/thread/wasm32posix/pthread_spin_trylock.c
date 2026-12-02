#include "pthread_impl.h"
#include "kandelo_psync_impl.h"
#include <errno.h>

int pthread_spin_trylock(pthread_spinlock_t *s)
{
	if (*(volatile int *)s == KANDELO_SPIN_SHARED)
		return __kandelo_pthread_result(__kandelo_pthread_call(KANDELO_PSYNC_SPIN_TRYLOCK, s, 0, 0, 0, 0, 0));
	return a_cas(s, 0, EBUSY);
}
