#include "pthread_impl.h"
#include "kandelo_psync_impl.h"

int pthread_mutex_init(pthread_mutex_t *restrict m, const pthread_mutexattr_t *restrict a)
{
	unsigned type = a ? a->__attr : 0;
	if (type & KANDELO_MUTEX_SHARED) {
		int result = __kandelo_pthread_result(__kandelo_pthread_call(KANDELO_PSYNC_MUTEX_INIT, m, __kandelo_mutex_attributes(type), 0, 0, 0, 0));
		if (result) return result;
	}
	*m = (pthread_mutex_t){0};
	m->_m_type = type;
	m->__u.__i[3] = (type >> 8) & 0xff;
	return 0;
}
