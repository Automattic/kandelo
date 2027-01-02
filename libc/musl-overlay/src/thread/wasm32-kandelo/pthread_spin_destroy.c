#include "pthread_impl.h"
#include "kandelo_psync_impl.h"

int pthread_spin_destroy(pthread_spinlock_t *s)
{
	if (*(volatile int *)s == KANDELO_SPIN_SHARED)
		return __kandelo_pthread_result(__kandelo_pthread_call(KANDELO_PSYNC_SPIN_DESTROY, s, 0, 0, 0, 0, 0));
	return 0;
}
