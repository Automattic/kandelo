#include "pthread_impl.h"
#include "kandelo_psync_impl.h"

int __pthread_rwlock_tryrdlock(pthread_rwlock_t *rw)
{
	if (rw->_rw_shared)
		return __kandelo_pthread_result(__kandelo_pthread_call(KANDELO_PSYNC_RWLOCK_TRYRDLOCK, rw, 0, 0, 0, 0, 0));
	int val, cnt;
	do {
		val = rw->_rw_lock;
		cnt = val & 0x7fffffff;
		if (cnt == 0x7fffffff) return EBUSY;
		if (cnt == 0x7ffffffe) return EAGAIN;
	} while (a_cas(&rw->_rw_lock, val, val+1) != val);
	return 0;
}

weak_alias(__pthread_rwlock_tryrdlock, pthread_rwlock_tryrdlock);
