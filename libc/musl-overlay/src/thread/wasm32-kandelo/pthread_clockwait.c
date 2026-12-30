#include "pthread_impl.h"
#include "kandelo_psync_impl.h"

__attribute__((visibility("hidden")))
int __kandelo_cond_clockwait(pthread_cond_t *, pthread_mutex_t *, clockid_t, const struct timespec *);

int pthread_mutex_clocklock(pthread_mutex_t *restrict m, clockid_t clock, const struct timespec *restrict at)
{
	if (m->_m_type & KANDELO_MUTEX_SHARED)
		return __kandelo_pthread_result(__kandelo_pthread_call(KANDELO_PSYNC_MUTEX_LOCK, m, __kandelo_mutex_attributes(m->_m_type), clock, at, 0, 1));
	return pthread_mutex_timedlock(m, at);
}

int pthread_cond_clockwait(pthread_cond_t *restrict c, pthread_mutex_t *restrict m,
	clockid_t clock, const struct timespec *restrict at)
{
	if (c->_c_shared) {
		if (clock != CLOCK_REALTIME && clock != CLOCK_MONOTONIC) return EINVAL;
		return __kandelo_cond_clockwait(c, m, clock, at);
	}
	return pthread_cond_timedwait(c, m, at);
}

int pthread_rwlock_clockrdlock(pthread_rwlock_t *restrict rw, clockid_t clock, const struct timespec *restrict at)
{
	if (rw->_rw_shared)
		return __kandelo_pthread_result(__kandelo_pthread_call(KANDELO_PSYNC_RWLOCK_RDLOCK, rw, 0, clock, at, 0, 1));
	return pthread_rwlock_timedrdlock(rw, at);
}

int pthread_rwlock_clockwrlock(pthread_rwlock_t *restrict rw, clockid_t clock, const struct timespec *restrict at)
{
	if (rw->_rw_shared)
		return __kandelo_pthread_result(__kandelo_pthread_call(KANDELO_PSYNC_RWLOCK_WRLOCK, rw, 0, clock, at, 0, 1));
	return pthread_rwlock_timedwrlock(rw, at);
}
