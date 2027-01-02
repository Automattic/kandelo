#define KANDELO_PSYNC_STRONG
#include "pthread_impl.h"
#include "kandelo_psync_impl.h"

int pthread_spin_init(pthread_spinlock_t *s, int pshared)
{
	if (pshared > 1U) return EINVAL;
	if (pshared) {
		long result = __kandelo_psync_call(KANDELO_PSYNC_SPIN_INIT, s, 0, 0, 0, 0);
		if (result < 0) return -result;
	}
	*s = pshared ? KANDELO_SPIN_SHARED : 0;
	return 0;
}
