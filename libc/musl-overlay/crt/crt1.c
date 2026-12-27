/*
 * crt1.c — Wasm-specific CRT entry point.
 *
 * This replaces musl's standard crt1.c for the wasm32posix target.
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
#include <stdint.h>
#include <sys/mman.h>
#include <bits/kandelo_limits.h>
#include "libc.h"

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

__attribute__((import_module("kernel"), import_name("kernel_get_argc")))
int kernel_get_argc(void);
__attribute__((import_module("kernel"), import_name("kernel_argv_read")))
int kernel_argv_read(unsigned, unsigned char *, unsigned);
__attribute__((import_module("kernel"), import_name("kernel_environ_count")))
int kernel_environ_count(void);
__attribute__((import_module("kernel"), import_name("kernel_environ_get")))
int kernel_environ_get(unsigned, unsigned char *, unsigned);

static _Noreturn void startup_contract_failure(void)
{
	/* No libc state has been published yet. A trap is the only truthful
	 * failure at this boundary; continuing would launch with partial metadata. */
	__builtin_trap();
}

static void add_startup_entry_length(size_t *string_bytes, int length)
{
	if (length < 0
	    || (size_t)length >= KANDELO_POSIX_ARG_MAX_BYTES - *string_bytes)
		startup_contract_failure();
	*string_bytes += (size_t)length + 1;
}

/*
 * The bytes a string at next may have before the room ends at end, not
 * counting its NUL.
 *
 * Each string may use all the room that is left, so no table of the lengths
 * the first queries returned is needed. If a string were longer now, the copy
 * would fail with ERANGE, or the last string would not fit. _start checks that
 * they fill the room exactly.
 */
static unsigned startup_room(const unsigned char *next, const unsigned char *end)
{
	if (next == end) startup_contract_failure();
	return (unsigned)(end - next) - 1;
}

/* End the string of length bytes that was copied to next. */
static unsigned char *end_startup_entry(unsigned char *next, int length, unsigned room)
{
	if (length < 0 || (unsigned)length > room) startup_contract_failure();
	next[length] = 0;
	return next + length + 1;
}

__attribute__((export_name("_start")))
void _start(void)
{
	/*
	 * LLVM initializes main-thread TLS before this exported entry runs. The
	 * syscall channel is also live, so an ordinary anonymous mmap can own the
	 * exact argv/env table for the complete libc lifetime.
	 */
	int raw_argc = kernel_get_argc();
	int raw_envc = kernel_environ_count();
	if (raw_argc < 0 || raw_envc < 0)
		startup_contract_failure();

	unsigned argc = (unsigned)raw_argc;
	unsigned envc = (unsigned)raw_envc;
	size_t pointer_entries = (size_t)argc + envc + 2;
	if (pointer_entries > SIZE_MAX / sizeof(char *))
		startup_contract_failure();
	size_t represented_bytes = pointer_entries * sizeof(char *);
	if (represented_bytes > KANDELO_POSIX_ARG_MAX_BYTES)
		startup_contract_failure();

	size_t string_bytes = 0;
	unsigned i;
	for (i = 0; i < argc; i++)
		add_startup_entry_length(&string_bytes, kernel_argv_read(i, 0, 0));
	for (i = 0; i < envc; i++)
		add_startup_entry_length(&string_bytes, kernel_environ_get(i, 0, 0));
	if (string_bytes > KANDELO_POSIX_ARG_MAX_BYTES - represented_bytes)
		startup_contract_failure();

	/*
	 * Preserve the historical empty-argv fallback without charging its static
	 * "a.out" bytes to caller-provided ARG_MAX metadata.
	 */
	unsigned startup_argc = argc ? argc : 1;
	size_t start_words = (size_t)startup_argc + envc + 5;
	if (start_words > SIZE_MAX / sizeof(long))
		startup_contract_failure();
	size_t start_bytes = start_words * sizeof(long);
	if (string_bytes > SIZE_MAX - start_bytes)
		startup_contract_failure();
	size_t mapping_bytes = start_bytes + string_bytes;

	long *start_data = mmap(
		0,
		mapping_bytes,
		PROT_READ | PROT_WRITE,
		MAP_PRIVATE | MAP_ANONYMOUS,
		-1,
		0);
	if (start_data == MAP_FAILED)
		startup_contract_failure();
	unsigned char *next = (unsigned char *)start_data + start_bytes;
	const unsigned char *end = next + string_bytes;

	if (!argc) {
		static char prog_name[] = "a.out";
		start_data[1] = (long)prog_name;
	}
	for (i = 0; i < argc; i++) {
		unsigned room = startup_room(next, end);
		start_data[1 + i] = (long)next;
		next = end_startup_entry(next, kernel_argv_read(i, next, room), room);
	}

	start_data[0] = startup_argc;
	start_data[1 + startup_argc] = 0;
	for (i = 0; i < envc; i++) {
		unsigned room = startup_room(next, end);
		start_data[2 + startup_argc + i] = (long)next;
		next = end_startup_entry(next, kernel_environ_get(i, next, room), room);
	}
	if (next != end)
		startup_contract_failure();

	start_data[2 + startup_argc + envc] = 0;
	start_data[3 + startup_argc + envc] = 0;
	start_data[4 + startup_argc + envc] = 0;
	_start_c(start_data);
}
