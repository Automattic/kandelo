#include "kandelo_psync_impl.h"
#include <limits.h>
#include "pthread_impl.h"

int sem_trywait(sem_t *sem)
{
	if (__kandelo_sem_is_shared(sem))
		return __kandelo_sem_operation(KANDELO_PSYNC_SEM_TRYWAIT, sem, 0, 0, 0);
	int val;
	while ((val=sem->__val[0]) & SEM_VALUE_MAX) {
		if (a_cas(sem->__val, val, val-1)==val) return 0;
	}
	errno = EAGAIN;
	return -1;
}
