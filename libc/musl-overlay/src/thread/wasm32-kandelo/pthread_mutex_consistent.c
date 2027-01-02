#include "pthread_impl.h"
#include "kandelo_psync_impl.h"
#include "atomic.h"

int pthread_mutex_consistent(pthread_mutex_t *m)
{
	if (m->_m_type & KANDELO_MUTEX_SHARED)
		return __kandelo_pthread_result(__kandelo_pthread_call(KANDELO_PSYNC_MUTEX_CONSISTENT, m, __kandelo_mutex_attributes(m->_m_type), 0, 0, 0, 0));
	int old = m->_m_lock;
	int own = old & 0x3fffffff;
	if (!(m->_m_type & 4) || !own || !(old & 0x40000000))
		return EINVAL;
	if (own != __pthread_self()->tid)
		return EPERM;
	a_and(&m->_m_lock, ~0x40000000);
	return 0;
}
