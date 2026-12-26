/*
 * Wasm setjmp/longjmp runtime — provides the helper functions called
 * by LLVM's WebAssemblyLowerEmscriptenEHSjLj pass.
 *
 * Based on wasi-libc implementation:
 * https://github.com/WebAssembly/wasi-libc/blob/main/libc-top-half/libc/musl/src/setjmp/wasm32/rt.c
 *
 * Reference:
 *   https://github.com/llvm/llvm-project/pull/84137
 *   https://docs.google.com/document/d/1ZvTPT36K5jjiedF8MCXbEmYjULJjI723aOAks1IdLLg/edit
 */

#include <stddef.h>
#include <stdint.h>
#include <setjmp.h>

/* Wasm globals from stack_overflow.S. A missing .globaltype makes clang
 * emit a data symbol and the link fails with a symbol type mismatch. */
#if __SIZEOF_POINTER__ == 8
__asm__(
	".globaltype __stack_limit, i64\n"
	".globaltype __stack_base, i64\n");
#else
__asm__(
	".globaltype __stack_limit, i32\n"
	".globaltype __stack_base, i32\n");
#endif
__asm__(
	".globaltype __stack_check_suspend, i32\n");

/*
 * function prototypes
 */
void __wasm_setjmp(void *env, uint32_t label, void *func_invocation_id);
uint32_t __wasm_setjmp_test(void *env, void *func_invocation_id);
void __wasm_longjmp(void *env, int val);
#ifdef __PIC__
/* libc.so. The program has these (libc/glue/dlopen.c). */
#define __wasm_posix_caught_handler_depth __kandelo_caught_handler_depth
#define __wasm_posix_longjmp_cleanup __kandelo_longjmp_cleanup
#endif
unsigned long __wasm_posix_caught_handler_depth(void);
void __wasm_posix_longjmp_cleanup(unsigned long target_depth);

/*
 * jmp_buf should have large enough size and alignment to contain
 * this structure.
 */
struct jmp_buf_impl {
	void *func_invocation_id;
	uint32_t label;

	/*
	 * This is a temporary storage used by the communication between
	 * __wasm_longjmp and WebAssemblyLowerEmscriptenEHSjLj-generated
	 * logic.
	 * Ideally, this can be replaced with multivalue.
	 */
	struct arg {
		void *env;
		int val;
	} arg;

	/* Target caught-handler depth for generic and signal-aware longjmp.
	 * This stays inside the existing architecture jmp_buf storage. */
	unsigned long handler_depth;

	/* Shadow-stack window at setjmp time. longjmp restores it before the
	 * landing pad assigns __stack_pointer, and suspends the check across
	 * that assignment when the pointer is still on another stack. */
	uintptr_t stack_limit;
	uintptr_t stack_base;
};

_Static_assert(sizeof(struct jmp_buf_impl) <= sizeof(__jmp_buf),
	"Wasm setjmp runtime exceeds architecture jmp_buf storage");

void
__wasm_setjmp(void *env, uint32_t label, void *func_invocation_id)
{
	struct jmp_buf_impl *jb = env;
	if (label == 0) { /* ABI contract */
		__builtin_trap();
	}
	if (func_invocation_id == NULL) { /* sanity check */
		__builtin_trap();
	}
	jb->func_invocation_id = func_invocation_id;
	jb->label = label;
	jb->handler_depth = __wasm_posix_caught_handler_depth();
	{
		uintptr_t stack_limit, stack_base;
		__asm__ volatile("global.get __stack_limit\nlocal.set %0" : "=r"(stack_limit));
		__asm__ volatile("global.get __stack_base\nlocal.set %0" : "=r"(stack_base));
		jb->stack_limit = stack_limit;
		jb->stack_base = stack_base;
	}
}

uint32_t
__wasm_setjmp_test(void *env, void *func_invocation_id)
{
	struct jmp_buf_impl *jb = env;
	if (jb->label == 0) { /* ABI contract */
		__builtin_trap();
	}
	if (func_invocation_id == NULL) { /* sanity check */
		__builtin_trap();
	}
	if (jb->func_invocation_id == func_invocation_id) {
		/* The landing pad has restored this frame's pointer, which lies
		 * inside the window longjmp just published. Intermediate pads
		 * return 0 and must keep the check suspended. */
		__asm__ volatile("i32.const 0\nglobal.set __stack_check_suspend");
		return jb->label;
	}
	return 0;
}

void
__wasm_longjmp(void *env, int val)
{
	struct jmp_buf_impl *jb = env;
	struct arg *arg = &jb->arg;
	uintptr_t stack_limit = jb->stack_limit;
	uintptr_t stack_base = jb->stack_base;
	/* Cleanup still runs on the current stack, inside its window. */
	__wasm_posix_longjmp_cleanup(jb->handler_depth);
	/*
	 * C standard says:
	 * The longjmp function cannot cause the setjmp macro to return
	 * the value 0; if val is 0, the setjmp macro returns the value 1.
	 */
	if (val == 0) {
		val = 1;
	}
	arg->env = env;
	arg->val = val;
	/* Suspend before narrowing the window. This function must not call
	 * anything after that: its epilogue would assign a pointer the new
	 * window does not contain. The throw does not return. */
	__asm__ volatile(
		"i32.const 1\n"
		"global.set __stack_check_suspend\n"
		"local.get %0\n"
		"global.set __stack_limit\n"
		"local.get %1\n"
		"global.set __stack_base\n"
		:: "r"(stack_limit), "r"(stack_base)
		: "memory");
	__builtin_wasm_throw(1, arg); /* 1 == C_LONGJMP */
}
