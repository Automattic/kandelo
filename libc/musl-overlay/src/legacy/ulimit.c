/* musl overlay: ulimit() follows POSIX for commands and large limits.
 *
 * POSIX defines UL_GETFSIZE and UL_SETFSIZE and requires EINVAL for any other
 * command. musl ignored the command and returned the file-size limit for all
 * of them, so bash's configure probe `ulimit(4, 0L)` ("can ulimit report the
 * descriptor limit?") succeeded and bash would have read the file-size limit
 * as its descriptor limit. The result is the limit in 512-byte blocks; an
 * unlimited or too-large limit is reported as LONG_MAX rather than truncated,
 * which on wasm32's 32-bit long had turned RLIM_INFINITY into -1. */
#include <errno.h>
#include <limits.h>
#include <stdarg.h>
#include <sys/resource.h>
#include <ulimit.h>

long ulimit(int cmd, ...)
{
	struct rlimit rl;
	if (cmd != UL_GETFSIZE && cmd != UL_SETFSIZE) {
		errno = EINVAL;
		return -1;
	}
	if (getrlimit(RLIMIT_FSIZE, &rl)) return -1;
	if (cmd == UL_SETFSIZE) {
		long val;
		va_list ap;
		va_start(ap, cmd);
		val = va_arg(ap, long);
		va_end(ap);
		rl.rlim_cur = 512ULL * val;
		if (setrlimit(RLIMIT_FSIZE, &rl)) return -1;
	}
	if (rl.rlim_cur == RLIM_INFINITY || rl.rlim_cur / 512 > LONG_MAX)
		return LONG_MAX;
	return rl.rlim_cur / 512;
}
