#include "pthread_impl.h"
#include "kandelo_psync_impl.h"

int pthread_rwlock_destroy(pthread_rwlock_t *rw)
{
	if (rw->_rw_shared)
		return __kandelo_pthread_result(__kandelo_pthread_call(KANDELO_PSYNC_RWLOCK_DESTROY, rw, 0, 0, 0, 0, 0));
	return 0;
}
