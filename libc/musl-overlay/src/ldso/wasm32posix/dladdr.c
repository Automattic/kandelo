#define _GNU_SOURCE
#include <dlfcn.h>
#include <limits.h>
#include <stdint.h>
#include <unistd.h>
#include "lock.h"

/*
 * dladdr (POSIX.1-2024) for Kandelo.
 *
 * In a program that can load libraries, the loader (libc/glue/dlopen.c) says
 * which library an address is in and names the symbol there. Any other
 * function or static data belongs to the program. The heap, stacks and mapped
 * files lie above the program's data and belong to no object.
 *
 * Like the musl and glibc dynamic linkers, dli_fname names the main program's
 * file, which the kernel reports as /proc/self/exe (the resolved path the
 * process was executed from). Programs that locate their own installation this
 * way, such as LLVM's getMainExecutable(), depend on it.
 *
 * The name is read once per program image: fork keeps the executable, and
 * exec starts a new image.
 */

/* Weak, so that dladdr() alone doesn't make a program contain the loader. */
extern hidden __attribute__((__weak__)) int __kandelo_loader_dladdr(uintptr_t, Dl_info *);
extern hidden char __data_end[];

static char exe_path[PATH_MAX];
static int exe_len = -1;
static volatile int lock[1];

int dladdr(const void *addr, Dl_info *info)
{
	Dl_info found = {0};
	if (!addr) return 0;
	if (__kandelo_loader_dladdr && __kandelo_loader_dladdr((uintptr_t)addr, &found)) {
		*info = found;
		return 1;
	}
	if ((uintptr_t)addr >= (uintptr_t)__data_end) return 0;
	LOCK(lock);
	if (exe_len < 0) {
		ssize_t n = readlink("/proc/self/exe", exe_path, sizeof exe_path - 1);
		if (n >= 0) {
			exe_path[n] = 0;
			exe_len = n;
		}
	}
	int known = exe_len >= 0;
	UNLOCK(lock);
	if (!known) return 0;
	found.dli_fname = exe_path;
	*info = found;
	return 1;
}
