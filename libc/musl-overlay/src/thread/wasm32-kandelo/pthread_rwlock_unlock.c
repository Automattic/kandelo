#include "pthread_impl.h"
#include "kandelo_psync_impl.h"

int __pthread_rwlock_unlock(pthread_rwlock_t *rw)
{
	if (rw->_rw_shared)
		return __kandelo_pthread_result(__kandelo_pthread_call(KANDELO_PSYNC_RWLOCK_UNLOCK, rw, 0, 0, 0, 0, 0));
	int val, cnt, waiters, new, priv = rw->_rw_shared^128;

	do {
		val = rw->_rw_lock;
		cnt = val & 0x7fffffff;
		waiters = rw->_rw_waiters;
		new = (cnt == 0x7fffffff || cnt == 1) ? 0 : val-1;
	} while (a_cas(&rw->_rw_lock, val, new) != val);

	if (!new && (waiters || val<0))
		__wake(&rw->_rw_lock, cnt, priv);

	return 0;
}

weak_alias(__pthread_rwlock_unlock, pthread_rwlock_unlock);
