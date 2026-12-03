#include "pthread_impl.h"
#include "kandelo_psync_impl.h"

int __pthread_rwlock_trywrlock(pthread_rwlock_t *rw)
{
	if (rw->_rw_shared)
		return __kandelo_pthread_result(__kandelo_pthread_call(KANDELO_PSYNC_RWLOCK_TRYWRLOCK, rw, 0, 0, 0, 0, 0));
	if (a_cas(&rw->_rw_lock, 0, 0x7fffffff)) return EBUSY;
	return 0;
}

weak_alias(__pthread_rwlock_trywrlock, pthread_rwlock_trywrlock);
