#define KANDELO_PSYNC_STRONG
#include "pthread_impl.h"
#include "kandelo_psync_impl.h"

int pthread_barrierattr_setpshared(pthread_barrierattr_t *a, int pshared)
{
	if (pshared > 1U) return EINVAL;
	if (pshared) {
		int result = __kandelo_psync_enable();
		if (result) return result;
	}
	a->__attr = pshared ? INT_MIN : 0;
	return 0;
}
