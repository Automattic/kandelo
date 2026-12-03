#include "kandelo_psync_impl.h"
#include <limits.h>
#include "pthread_impl.h"

static void cleanup(void *p)
{
	a_dec(p);
}

static int wait_clock(sem_t *sem, clockid_t clock, const struct timespec *at)
{
	pthread_testcancel();

	if (__kandelo_sem_is_shared(sem))
		return __kandelo_sem_operation(at ? KANDELO_PSYNC_SEM_TIMEDWAIT
		    : KANDELO_PSYNC_SEM_WAIT, sem, clock, at, 1);

	if (!sem_trywait(sem)) return 0;

	int spins = 100;
	while (spins-- && !(sem->__val[0] & SEM_VALUE_MAX) && !sem->__val[1])
		a_spin();

	while (sem_trywait(sem)) {
		int r, priv = sem->__val[2];
		a_inc(sem->__val+1);
		a_cas(sem->__val, 0, 0x80000000);
		pthread_cleanup_push(cleanup, (void *)(sem->__val+1));
		r = __timedwait_cp(sem->__val, 0x80000000, clock, at, priv);
		pthread_cleanup_pop(1);
		if (r) {
			errno = r;
			return -1;
		}
	}
	return 0;
}

int sem_timedwait(sem_t *restrict sem, const struct timespec *restrict at)
{
	return wait_clock(sem, CLOCK_REALTIME, at);
}

int sem_clockwait(sem_t *restrict sem, clockid_t clock, const struct timespec *restrict at)
{
	if (clock != CLOCK_REALTIME && clock != CLOCK_MONOTONIC) {
		errno = EINVAL;
		return -1;
	}
	return wait_clock(sem, clock, at);
}
