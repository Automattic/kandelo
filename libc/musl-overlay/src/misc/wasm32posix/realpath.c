#include <errno.h>
#include <limits.h>
#include <stdlib.h>

#include "syscall.h"

char *realpath(const char *restrict filename, char *restrict resolved)
{
	char *output = resolved;
	int allocated = 0;

	if (!filename) {
		errno = EINVAL;
		return 0;
	}
	if (!output) {
		output = malloc(PATH_MAX);
		if (!output) return 0;
		allocated = 1;
	}

	/* WHY: upstream musl walks the path itself, calling readlink on every
	 * prefix, and the kernel walks each prefix again from the root: a path d
	 * components deep costs d syscalls and O(d^2) lookups. Kandelo's kernel
	 * already resolves pathnames with the walker every path syscall uses, and
	 * SYS_realpath returns its canonical result, so one syscall gives the same
	 * lookups, permission checks, mount crossings and symlink limit. The
	 * buffer leaves one byte for the terminating NUL. */
	long length = __syscall(SYS_realpath, filename, output, PATH_MAX - 1);
	if (length < 0) {
		if (allocated) free(output);
		errno = length == -ERANGE ? ENAMETOOLONG : (int)-length;
		return 0;
	}
	if (length >= PATH_MAX) {
		if (allocated) free(output);
		errno = ENAMETOOLONG;
		return 0;
	}
	output[length] = 0;
	return output;
}
