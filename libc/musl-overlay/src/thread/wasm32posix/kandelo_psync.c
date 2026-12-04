/*
 * The versioned import only negotiates the request number. Issuing waits
 * through libc's syscall glue preserves ordinary signals and cancellation.
 */
#define KANDELO_PSYNC_STRONG
#include "kandelo_psync_impl.h"
#include "atomic.h"
#include "syscall.h"
#include <stdint.h>

__attribute__((import_module(KANDELO_PSYNC_MODULE), import_name(KANDELO_PSYNC_IMPORT)))
int __kandelo_psync_v1(uint32_t *info, unsigned capacity, unsigned flags);

static volatile int request_number;

/*
 * The channel glue calls this only after delivery of an EINTR completion
 * with SA_RESTART. Match the negotiated request without making the base
 * glue link the extension or depend on its adapter-specific number.
 */
__attribute__((visibility("hidden")))
int __kandelo_psync_restartable(long request, long long operation)
{
	int cached = __atomic_load_n(&request_number, __ATOMIC_ACQUIRE);
	return cached > 0 && request == cached
		&& (operation == KANDELO_PSYNC_SEM_WAIT || operation == KANDELO_PSYNC_SEM_TIMEDWAIT);
}

static int negotiate(void)
{
	uint32_t info[KANDELO_PSYNC_PACKET_BYTES / sizeof(uint32_t)];
	int result = __kandelo_psync_v1(info, sizeof info, 0);
	if (result < 0) return result;
	if (result != sizeof info
	    || info[KANDELO_PSYNC_MAGIC_OFFSET / sizeof(uint32_t)] != KANDELO_PSYNC_MAGIC
	    || info[KANDELO_PSYNC_VERSION_OFFSET / sizeof(uint32_t)] != KANDELO_PSYNC_VERSION)
		return -ENOSYS;
	uint32_t number = info[KANDELO_PSYNC_REQUEST_OFFSET / sizeof(uint32_t)];
	return number && number <= INT_MAX ? (int)number : -ENOSYS;
}

static int psync_request_number(void)
{
	int request = __atomic_load_n(&request_number, __ATOMIC_ACQUIRE);
	if (!request) {
		/* A fork can copy this word while another thread negotiates. Publish
		 * only a complete result so the child can always negotiate on its
		 * own if it inherited zero. Concurrent first callers may negotiate. */
		request = negotiate();
		int cached = a_cas(&request_number, 0, request);
		if (cached) request = cached;
	}
	return request;
}

int __kandelo_psync_enable(void)
{
	int request = psync_request_number();
	return request < 0 ? -request : 0;
}

long __kandelo_psync_call(unsigned op, const void *object, unsigned initial,
	clockid_t clock, const void *payload, int cancel)
{
	int request = psync_request_number();
	if (request < 0) return request;
	if (cancel)
		return __syscall_cp(request, op, object, initial, clock, payload, 0);
	return __syscall(request, op, object, initial, clock, payload, 0);
}
