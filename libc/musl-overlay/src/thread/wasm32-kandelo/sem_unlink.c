#include <errno.h>
#include <semaphore.h>
#include <sys/mman.h>

int sem_unlink(const char *name)
{
	int result = shm_unlink(name);
	/* A denied removal in the sticky /dev/shm directory is reported
	 * as EACCES by the semaphore interface. */
	if (result == -1 && errno == EPERM) errno = EACCES;
	return result;
}
