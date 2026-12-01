#ifndef KANDELO_PSYNC_IMPL_H
#define KANDELO_PSYNC_IMPL_H

#include <bits/kandelo_psync.h>
#include <errno.h>
#include <limits.h>
#include <semaphore.h>
#include <time.h>

/*
 * Only initializers may pull the negotiation import out of libc.a. Existing
 * operation paths weakly reference this wrapper so a private-only executable
 * can still link without the extension.
 */
#ifdef KANDELO_PSYNC_STRONG
#define KANDELO_PSYNC_LINKAGE __attribute__((visibility("hidden")))
#else
#define KANDELO_PSYNC_LINKAGE __attribute__((__weak__, visibility("hidden")))
#endif

KANDELO_PSYNC_LINKAGE long __kandelo_psync_call(unsigned op, const void *object,
	unsigned initial, clockid_t clock, const struct timespec *deadline, int cancel);

static inline int __kandelo_sem_is_shared(const sem_t *sem)
{
	return sem->__val[2] == 0;
}

/* Also used to write the temporary inode before sem_open publishes it. */
static inline void __kandelo_sem_set_words(sem_t *sem, int shared, unsigned value)
{
	sem->__val[0] = value;
	sem->__val[1] = 0;
	sem->__val[2] = shared ? 0 : 128;
	sem->__val[3] = shared ? value : 0;
}

static inline int __kandelo_sem_errno(long result)
{
	if (result < 0) {
		errno = -result;
		return -1;
	}
	return result;
}

#ifndef KANDELO_PSYNC_STRONG
static inline int __kandelo_sem_operation(unsigned op, sem_t *sem, clockid_t clock,
	const struct timespec *deadline, int cancel)
{
	if (!__kandelo_psync_call) return __kandelo_sem_errno(-ENOSYS);
	return __kandelo_sem_errno(__kandelo_psync_call(op, sem, sem->__val[3], clock, deadline, cancel));
}
#endif

#endif
