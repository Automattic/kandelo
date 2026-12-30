#include "pthread_impl.h"
#include "kandelo_psync_impl.h"

int pthread_cond_destroy(pthread_cond_t *c)
{
	if (c->_c_shared)
		return __kandelo_pthread_result(__kandelo_pthread_call(KANDELO_PSYNC_COND_DESTROY, c, c->_c_clock, 0, 0, 0, 0));
	return 0;
}
