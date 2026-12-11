#include "kandelo_psync_impl.h"
#include <limits.h>

int sem_getvalue(sem_t *restrict sem, int *restrict valp)
{
	int val;
	if (__kandelo_sem_is_shared(sem)) {
		val = __kandelo_sem_operation(KANDELO_PSYNC_SEM_GETVALUE, sem, 0, 0, 0);
		if (val < 0) return -1;
		*valp = val;
		return 0;
	}
	val = sem->__val[0];
	*valp = val & SEM_VALUE_MAX;
	return 0;
}
