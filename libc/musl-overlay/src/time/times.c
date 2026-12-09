#include <sys/times.h>
#include <sys/resource.h>
#include <time.h>
#include <limits.h>

/* Kandelo: musl issues SYS_times, which the kernel does not route. Answering
 * here from getrusage and the monotonic clock gives the same numbers without
 * a new syscall descriptor, which would change the ABI-56 program surface
 * (docs/persistent-program-compatibility.md). Clock ticks are
 * sysconf(_SC_CLK_TCK), 100 per second. */

#define TICKS_PER_SEC 100

static clock_t ticks(struct timeval tv)
{
	if (tv.tv_sec < 0) return 0;
	if (tv.tv_sec > (LONG_MAX - TICKS_PER_SEC) / TICKS_PER_SEC) return LONG_MAX;
	return tv.tv_sec * TICKS_PER_SEC + tv.tv_usec / (1000000 / TICKS_PER_SEC);
}

clock_t times(struct tms *tms)
{
	struct timespec now;

	if (tms) {
		struct rusage self, children;
		if (getrusage(RUSAGE_SELF, &self) || getrusage(RUSAGE_CHILDREN, &children))
			return -1;
		tms->tms_utime = ticks(self.ru_utime);
		tms->tms_stime = ticks(self.ru_stime);
		tms->tms_cutime = ticks(children.ru_utime);
		tms->tms_cstime = ticks(children.ru_stime);
	}

	if (__clock_gettime(CLOCK_MONOTONIC, &now))
		return -1;
	/* Like Linux, an arbitrary origin that wraps; masking keeps a 32-bit
	 * result from ever reading as the error value. */
	unsigned long long t = (unsigned long long)now.tv_sec * TICKS_PER_SEC
		+ now.tv_nsec / (1000000000 / TICKS_PER_SEC);
	return (clock_t)(t & LONG_MAX);
}
