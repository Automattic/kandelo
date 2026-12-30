/*
 * Shadow-stack bounds for the main thread and each pthread.
 *
 * The assembly trampoline reads the globals defined beside this file.
 * Those globals start at 0. A base of 0 means "not published", so the
 * compiler check stays open until this file stores the real base.
 * Assignments here are not __stack_pointer assignments, so the inserted
 * check does not run on them. A function that then assigns __stack_pointer
 * must already have published a window that contains the new pointer.
 */

#include <stdint.h>
#include <string.h>
#include <sys/resource.h>
#include "pthread_impl.h"

/* These are wasm globals, defined by stack_overflow.S. Without .globaltype
 * in this unit, clang emits them as data symbols and the link fails. */
#if __SIZEOF_POINTER__ == 8
__asm__(
	".globaltype __stack_limit, i64\n"
	".globaltype __stack_base, i64\n");
#else
__asm__(
	".globaltype __stack_limit, i32\n"
	".globaltype __stack_base, i32\n");
#endif

#define GET_GLOBAL(name, out) \
	__asm__ volatile("global.get " name "\nlocal.set %0" : "=r"(out))
#define SET_GLOBAL(name, value) \
	__asm__ volatile("local.get %0\nglobal.set " name :: "r"(value))

extern unsigned char __stack_low[], __stack_high[];

static uintptr_t main_low, main_base;

static void set_limit(uintptr_t value) { SET_GLOBAL("__stack_limit", value); }
static void set_base(uintptr_t value) { SET_GLOBAL("__stack_base", value); }

static uintptr_t get_base(void)
{
	uintptr_t value;
	GET_GLOBAL("__stack_base", value);
	return value;
}

__attribute__((constructor(0)))
static void __kandelo_init_stack_bounds(void)
{
	uintptr_t low = (uintptr_t)__stack_low;
	uintptr_t high = (uintptr_t)__stack_high;
	main_low = low;
	main_base = high;
	set_limit(low);
	set_base(high);
}

/* First statement of a new thread. The instance did not run constructors,
 * so the window is still the wide initial one. The host has already set
 * __stack_pointer to this thread's stack top. */
void __kandelo_note_thread_stack(void)
{
	struct pthread *self = __pthread_self();
	uintptr_t base = (uintptr_t)self->stack;
	uintptr_t size = self->stack_size;
	uintptr_t limit = size > base ? 0 : base - size;
	set_limit(limit);
	set_base(base);
}

void __kandelo_note_stack_rlimit(uintptr_t rlim_ptr)
{
	struct rlimit rl;
	uintptr_t span, limit;
	unsigned long long soft;
	if (get_base() != main_base || main_base <= main_low)
		return;
	memcpy(&rl, (const void *)rlim_ptr, sizeof rl);
	soft = rl.rlim_cur;
	span = main_base - main_low;
	if (soft == RLIM_INFINITY || soft >= span)
		limit = main_low;
	else
		limit = main_base - (uintptr_t)soft;
	set_limit(limit);
}
