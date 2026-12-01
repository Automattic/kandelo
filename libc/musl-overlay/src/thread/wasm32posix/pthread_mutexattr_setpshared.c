#define KANDELO_PSYNC_STRONG
#include "pthread_impl.h"
#include "kandelo_psync_impl.h"

int pthread_mutexattr_setpshared(pthread_mutexattr_t *a, int pshared)
{
	if (pshared > 1U) return EINVAL;
	if (pshared) {
		int result = __kandelo_psync_enable();
		if (result) return result;
	}
	a->__attr &= ~128U;
	a->__attr |= pshared<<7;
	return 0;
}
