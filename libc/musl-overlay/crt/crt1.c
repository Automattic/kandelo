/*
 * crt1.c — Wasm-specific CRT entry point.
 *
 * This replaces musl's standard crt1.c for the wasm32-kandelo target.
 *
 * Clang for wasm32 mangles main depending on its signature:
 *   int main(int, char **) => __main_argc_argv
 *   int main(void)         => __main_void
 *
 * A main with a third parameter (envp) keeps the name main; the SDK's
 * compiler plugin (sdk/src/plugin/KandeloCallTypes.cpp) gives it a weak
 * __main_argc_argv that passes environ.
 *
 * We always call __main_argc_argv here. For programs that define
 * main(void), a weak fallback in __main_void.c bridges the gap
 * by forwarding __main_argc_argv -> __main_void.
 */

#include <features.h>
#include <sys/mman.h>
#include "libc.h"
#include "syscall.h"

#define START "_start"

#include "crt_arch.h"

int __main_argc_argv(int, char **);

weak void _init();
weak void _fini();
int __libc_start_main(int (*)(int, char **), int, char **,
	void (*)(), void(*)(), void(*)());

void _start_c(long *p)
{
	int argc = p[0];
	char **argv = (void *)(p+1);
	/*
	 * WHY no main pointer: __libc_start_main's stage 2 calls
	 * __main_argc_argv directly. Passing &main would put main in the
	 * indirect function table, and fork instrumentation must then assume
	 * every indirect call of main's Wasm type may reach main. Programs that
	 * daemonize from main (a fork whose child returns) would keep most of
	 * the program instrumented. See docs/plans/2026-10-02-fork-sinks.md.
	 */
	__libc_start_main(0, argc, argv, _init, _fini, 0);
}

__attribute__((export_name("_start")))
void _start(void)
{
	/*
	 * LLVM initializes main-thread TLS before this exported entry runs, and
	 * the syscall channel works. The kernel says how much there is to start
	 * with (arguments, environment, auxiliary vector) and writes it as other
	 * systems put it on a new stack.
	 *
	 * libc has no state yet that could report a failure, and to go on with
	 * less than the caller gave would hide it.
	 */
	long size = __syscall(SYS_startup, 0, 0);
	long *start = size <= 0 ? MAP_FAILED
		: mmap(0, size, PROT_READ|PROT_WRITE, MAP_PRIVATE|MAP_ANONYMOUS, -1, 0);
	if (start == MAP_FAILED || __syscall(SYS_startup, start, size) != size)
		__builtin_trap();
	_start_c(start);
}
