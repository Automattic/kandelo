#include "pthread_impl.h"
#include "kandelo_psync_impl.h"

int pthread_barrier_init(pthread_barrier_t *restrict b, const pthread_barrierattr_t *restrict a, unsigned count)
{
	if (count - 1 > INT_MAX - 1) return EINVAL;
	int shared = a && (a->__attr & INT_MIN);
	if (shared) {
		int result = __kandelo_pthread_result(__kandelo_pthread_call(KANDELO_PSYNC_BARRIER_INIT, b, count, 0, 0, 0, 0));
		if (result) return result;
	}
	*b = (pthread_barrier_t){0};
	b->_b_limit = (count - 1) | (shared ? INT_MIN : 0);
	return 0;
}
