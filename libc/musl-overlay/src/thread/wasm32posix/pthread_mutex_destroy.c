#include "pthread_impl.h"
#include "kandelo_psync_impl.h"

int pthread_mutex_destroy(pthread_mutex_t *mutex)
{
	if (mutex->_m_type & KANDELO_MUTEX_SHARED)
		return __kandelo_pthread_result(__kandelo_pthread_call(KANDELO_PSYNC_MUTEX_DESTROY, mutex, __kandelo_mutex_attributes(mutex->_m_type), 0, 0, 0, 0));
	/* If the mutex being destroyed is process-shared and has nontrivial
	 * type (tracking ownership), it might be in the pending slot of a
	 * robust_list; wait for quiescence. */
	if (mutex->_m_type > 128) __vm_wait();
	return 0;
}
