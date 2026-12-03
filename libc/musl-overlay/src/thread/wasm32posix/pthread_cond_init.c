#include "pthread_impl.h"
#include "kandelo_psync_impl.h"

int pthread_cond_init(pthread_cond_t *restrict c, const pthread_condattr_t *restrict a)
{
	unsigned attr = a ? a->__attr : 0;
	unsigned clock = attr & 0x7fffffff;
	int shared = attr >> 31;
	if (shared) {
		int result = __kandelo_pthread_result(__kandelo_pthread_call(KANDELO_PSYNC_COND_INIT, c, clock, 0, 0, 0, 0));
		if (result) return result;
	}
	*c = (pthread_cond_t){0};
	c->_c_clock = clock;
	if (shared) c->_c_shared = (void *)-1;
	return 0;
}
