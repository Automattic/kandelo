#include "pthread_impl.h"
#include "kandelo_psync_impl.h"

int __pthread_mutex_lock(pthread_mutex_t *m)
{
	if (m->_m_type & KANDELO_MUTEX_SHARED)
		return __kandelo_pthread_result(__kandelo_pthread_call(KANDELO_PSYNC_MUTEX_LOCK, m, __kandelo_mutex_attributes(m->_m_type), 0, 0, 0, 1));
	if ((m->_m_type&15) == PTHREAD_MUTEX_NORMAL
	    && !a_cas(&m->_m_lock, 0, EBUSY))
		return 0;

	return __pthread_mutex_timedlock(m, 0);
}

weak_alias(__pthread_mutex_lock, pthread_mutex_lock);
