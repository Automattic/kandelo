#include "pthread_impl.h"
#include "kandelo_psync_impl.h"

int pthread_cond_broadcast(pthread_cond_t *c)
{
	if (c->_c_shared)
		return __kandelo_pthread_result(__kandelo_pthread_call(KANDELO_PSYNC_COND_BROADCAST, c, c->_c_clock, 0, 0, 0, 0));
	return __private_cond_signal(c, -1);
}
