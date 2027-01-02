#define KANDELO_PSYNC_STRONG
#include "kandelo_psync_impl.h"

int sem_init(sem_t *sem, int pshared, unsigned value)
{
	if (value > SEM_VALUE_MAX) {
		errno = EINVAL;
		return -1;
	}
	if (pshared && __kandelo_sem_errno(__kandelo_psync_call(
	    KANDELO_PSYNC_SEM_INIT, sem, value, 0, 0, 0)) < 0) return -1;
	__kandelo_sem_set_words(sem, pshared, value);
	return 0;
}
