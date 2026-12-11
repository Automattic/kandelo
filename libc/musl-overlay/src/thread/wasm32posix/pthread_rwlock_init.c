#include "pthread_impl.h"
#include "kandelo_psync_impl.h"

int pthread_rwlock_init(pthread_rwlock_t *restrict rw, const pthread_rwlockattr_t *restrict a)
{
	if (a && a->__attr[0]) {
		int result = __kandelo_pthread_result(__kandelo_pthread_call(KANDELO_PSYNC_RWLOCK_INIT, rw, 0, 0, 0, 0, 0));
		if (result) return result;
	}
	*rw = (pthread_rwlock_t){0};
	if (a) rw->_rw_shared = a->__attr[0]*128;
	return 0;
}
