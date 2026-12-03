#include "pthread_impl.h"
#include "kandelo_psync_impl.h"
#include <errno.h>

int pthread_spin_lock(pthread_spinlock_t *s)
{
	if (*(volatile int *)s == KANDELO_SPIN_SHARED)
		return __kandelo_pthread_result(__kandelo_pthread_call(KANDELO_PSYNC_SPIN_LOCK, s, 0, 0, 0, 0, 1));
	while (*(volatile int *)s || a_cas(s, 0, EBUSY)) a_spin();
	return 0;
}
