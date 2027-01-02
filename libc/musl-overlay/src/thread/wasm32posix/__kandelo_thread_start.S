/*
 * The one function that a host calls to run a thread, in an instance of the
 * program that is new:
 *
 *   int __kandelo_thread_start(int (*function)(void *), void *argument,
 *       void *stack, void *tls, void *thread_pointer);
 *
 * `stack` is the top of the thread's stack, `tls` the block for its
 * thread-local variables, or 0 if the program has none, and `function`,
 * `argument` and `thread_pointer` are what clone() was given. Returns what
 * `function` returns.
 *
 * Assembly, because no C code can run before the stack pointer is set.
 */

#if __SIZEOF_POINTER__ == 8
#define GP i64
#define GCONST i64.const
#define GAND i64.and
#define GEQZ i64.eqz
#else
#define GP i32
#define GCONST i32.const
#define GAND i32.and
#define GEQZ i32.eqz
#endif

	.globaltype	__stack_pointer, GP
	.functype	__wasm_init_tls (GP) -> ()
	.functype	__kandelo_run_thread (GP, GP, GP) -> (i32)

	.globl	__kandelo_thread_start
	.type	__kandelo_thread_start,@function
__kandelo_thread_start:
	.functype	__kandelo_thread_start (GP, GP, GP, GP, GP) -> (i32)
	/* Compiled code relies on a stack aligned to 16 bytes, and clone() may be
	 * given any address. On another alignment a function's 64-bit variadic
	 * arguments are read four bytes from where they were written. */
	local.get	2
	GCONST	-16
	GAND
	global.set	__stack_pointer
	block
	local.get	3
	GEQZ
	br_if	0
	local.get	3
	call	__wasm_init_tls
	end_block
	local.get	0
	local.get	1
	local.get	4
	call	__kandelo_run_thread
	end_function
