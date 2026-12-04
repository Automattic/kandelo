/*
 * Shadow-stack window for the main thread, each pthread, and SIGSEGV.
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
#include <signal.h>
#include <sys/resource.h>
#include "syscall.h"
#include "ksigaction.h"
#include "pthread_impl.h"

/* These are wasm globals, defined by stack_overflow.S. Without .globaltype
 * in this unit, clang emits them as data symbols and the link fails. */
#if __SIZEOF_POINTER__ == 8
__asm__(
	".globaltype __stack_limit, i64\n"
	".globaltype __stack_base, i64\n"
	".globaltype __kandelo_alt_low, i64\n"
	".globaltype __kandelo_alt_high, i64\n");
#else
__asm__(
	".globaltype __stack_limit, i32\n"
	".globaltype __stack_base, i32\n"
	".globaltype __kandelo_alt_low, i32\n"
	".globaltype __kandelo_alt_high, i32\n");
#endif

#define GET_GLOBAL(name, out) \
	__asm__ volatile("global.get " name "\nlocal.set %0" : "=r"(out))
#define SET_GLOBAL(name, value) \
	__asm__ volatile("local.get %0\nglobal.set " name :: "r"(value))

extern unsigned char __stack_low[], __stack_high[];

static uintptr_t main_low, main_base;

static void set_limit(uintptr_t value) { SET_GLOBAL("__stack_limit", value); }
static void set_base(uintptr_t value) { SET_GLOBAL("__stack_base", value); }
static void set_alt_low(uintptr_t value) { SET_GLOBAL("__kandelo_alt_low", value); }
static void set_alt_high(uintptr_t value) { SET_GLOBAL("__kandelo_alt_high", value); }

/* Process-wide, in the memory every thread shares. The trampoline loads
 * these directly. The alternate stack is per-thread and stays in globals. */
uintptr_t __kandelo_shared_segv_handler;
uintptr_t __kandelo_shared_segv_flags;

static uintptr_t get_base(void)
{
	uintptr_t value;
	GET_GLOBAL("__stack_base", value);
	return value;
}

static uintptr_t get_handler(void)
{
	return __atomic_load_n(&__kandelo_shared_segv_handler, __ATOMIC_RELAXED);
}

static uintptr_t get_flags(void)
{
	return __atomic_load_n(&__kandelo_shared_segv_flags, __ATOMIC_RELAXED);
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

static void note_rlimit(uintptr_t rlim_ptr)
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

/* Called only after a syscall succeeds. A worker thread's setrlimit does
 * not move the main instance's window: each thread is its own Wasm instance. */
void __kandelo_note_syscall_stack_bounds(long n, long long a1, long long a2,
		long long a3)
{
	if (n == SYS_rt_sigaction && a1 == SIGSEGV && (a2 != 0 || a3 != 0)) {
		struct k_sigaction ksa;
		/* A new action wins. A query leaves a2 zero and fills a3. */
		uintptr_t src = a2 != 0 ? (uintptr_t)a2 : (uintptr_t)a3;
		memcpy(&ksa, (const void *)src, sizeof ksa);
		__atomic_store_n(&__kandelo_shared_segv_handler,
			(uintptr_t)ksa.handler, __ATOMIC_RELAXED);
		__atomic_store_n(&__kandelo_shared_segv_flags,
			(uintptr_t)ksa.flags, __ATOMIC_RELAXED);
		return;
	}
	if (n == SYS_sigaltstack && a1 != 0) {
		stack_t ss;
		memcpy(&ss, (const void *)(uintptr_t)a1, sizeof ss);
		if (ss.ss_flags & SS_DISABLE) {
			set_alt_low(0);
			set_alt_high(0);
		} else {
			uintptr_t low = (uintptr_t)ss.ss_sp;
			set_alt_low(low);
			set_alt_high(low + (uintptr_t)ss.ss_size);
		}
		return;
	}
	if (n == SYS_prlimit64 && a1 == 0 && a2 == RLIMIT_STACK && a3 != 0)
		note_rlimit((uintptr_t)a3);
}

void __kandelo_invoke_overflow_handler(void)
{
	uintptr_t handler = get_handler();
	uintptr_t flags = get_flags();
	if (flags & SA_SIGINFO) {
		siginfo_t info;
		void (*sa)(int, siginfo_t *, void *);
		memset(&info, 0, sizeof info);
		info.si_signo = SIGSEGV;
		info.si_code = SEGV_MAPERR;
		sa = (void (*)(int, siginfo_t *, void *))handler;
		sa(SIGSEGV, &info, 0);
	} else {
		void (*sa)(int) = (void (*)(int))handler;
		sa(SIGSEGV);
	}
}
