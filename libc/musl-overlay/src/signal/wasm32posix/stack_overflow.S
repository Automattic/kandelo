/*
 * Shadow-stack overflow trampoline.
 *
 * The compiler inserts a call to __kandelo_stack_overflow before it commits
 * a __stack_pointer that would leave [__stack_limit, __stack_base]. This
 * function has no shadow frame: it either switches onto the alternate signal
 * stack and calls the C helper, or asks the host to kill the process with
 * SIGSEGV. A wasm trap cannot siglongjmp, so the failure path is a normal
 * call made while the call stack is still intact.
 *
 * Every global here is initialized to 0. LLVM cannot emit any other wasm
 * global initializer. A base of 0 means the window is not published yet, and
 * the compiler's check allows every assignment until crt or thread start
 * stores the real base. __stack_check_suspend is set only across a longjmp
 * that restores a pointer before the restored window contains it.
 */

#if __SIZEOF_POINTER__ == 8
#define GP i64
#define GCONST i64.const
#define GGT_U i64.gt_u
#define GAND i64.and
#define GEQZ i64.eqz
#define GLOAD i64.atomic.load 0
#else
#define GP i32
#define GCONST i32.const
#define GGT_U i32.gt_u
#define GAND i32.and
#define GEQZ i32.eqz
#define GLOAD i32.atomic.load 0
#endif

	.globaltype	__stack_pointer, GP

	.globl	__stack_limit
	.globaltype	__stack_limit, GP
__stack_limit:

	.globl	__stack_base
	.globaltype	__stack_base, GP
__stack_base:

	.globl	__stack_check_suspend
	.globaltype	__stack_check_suspend, i32
__stack_check_suspend:

	.globl	__stack_overflow_active
	.globaltype	__stack_overflow_active, i32
__stack_overflow_active:

	.globl	__kandelo_alt_low
	.globaltype	__kandelo_alt_low, GP
__kandelo_alt_low:

	.globl	__kandelo_alt_high
	.globaltype	__kandelo_alt_high, GP
__kandelo_alt_high:

	.functype	kernel_terminate_signal (i32) -> ()
	.import_module	kernel_terminate_signal, kernel
	.import_name	kernel_terminate_signal, kernel_terminate_signal

	.functype	__kandelo_invoke_overflow_handler () -> ()

	.globl	__kandelo_stack_overflow
	.type	__kandelo_stack_overflow,@function
__kandelo_stack_overflow:
	.functype	__kandelo_stack_overflow () -> ()
	global.get	__stack_overflow_active
	i32.eqz
	if
		GCONST	__kandelo_shared_segv_handler
		GLOAD
		GCONST	1
		GGT_U
		if
			GCONST	__kandelo_shared_segv_flags
			GLOAD
			GCONST	0x08000000
			GAND
			GEQZ
			if
				i32.const	11
				call	kernel_terminate_signal
				unreachable
			else
				global.get	__kandelo_alt_high
				global.get	__kandelo_alt_low
				GGT_U
				if
					i32.const	1
					global.set	__stack_overflow_active
					global.get	__kandelo_alt_low
					global.set	__stack_limit
					global.get	__kandelo_alt_high
					global.set	__stack_base
					global.get	__kandelo_alt_high
					global.set	__stack_pointer
					call	__kandelo_invoke_overflow_handler
					i32.const	11
					call	kernel_terminate_signal
					unreachable
				else
					i32.const	11
					call	kernel_terminate_signal
					unreachable
				end_if
			end_if
		else
			i32.const	11
			call	kernel_terminate_signal
			unreachable
		end_if
	else
		i32.const	11
		call	kernel_terminate_signal
		unreachable
	end_if
	end_function
