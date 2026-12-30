#include "pthread_impl.h"
#include "kandelo_psync_impl.h"

int pthread_barrier_destroy(pthread_barrier_t *b)
{
	if (b->_b_limit < 0)
		return __kandelo_pthread_result(__kandelo_pthread_call(KANDELO_PSYNC_BARRIER_DESTROY, b, (b->_b_limit & INT_MAX) + 1u, 0, 0, 0, 0));
	return 0;
}
