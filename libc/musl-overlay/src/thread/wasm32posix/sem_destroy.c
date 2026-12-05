#include "kandelo_psync_impl.h"

int sem_destroy(sem_t *sem)
{
	if (__kandelo_sem_is_shared(sem))
		return __kandelo_sem_operation(KANDELO_PSYNC_SEM_DESTROY, sem, 0, 0, 0);
	return 0;
}
