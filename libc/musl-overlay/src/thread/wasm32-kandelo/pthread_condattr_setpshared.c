#define KANDELO_PSYNC_STRONG
#include "pthread_impl.h"
#include "kandelo_psync_impl.h"

int pthread_condattr_setpshared(pthread_condattr_t *a, int pshared)
{
	if (pshared > 1U) return EINVAL;
	if (pshared) {
		int result = __kandelo_psync_enable();
		if (result) return result;
	}
	a->__attr &= 0x7fffffff;
	a->__attr |= (unsigned)pshared<<31;
	return 0;
}
