/*
 * __libc_start_main.c — Wasm-specific replacement for musl's version.
 *
 * On Wasm, clang generates `main` with signature (int, char**) -> int.
 * Standard musl calls main(argc, argv, envp) — 3 args — which causes
 * a Wasm call_indirect type mismatch. This version uses 2 args.
 *
 * Additionally, the standard __init_libc is replaced with a simplified
 * version for Wasm. No initial process stack carries an auxiliary vector,
 * so libc supplies one, and it avoids TLS init (single-threaded).
 */

#include <stdlib.h>
#include <unistd.h>
#include <errno.h>
#include <fcntl.h>
#include <stdint.h>
#include <elf.h>
#include "syscall.h"
#include "atomic.h"
#include "libc.h"
#include "pthread_impl.h"

static void dummy(void) {}
weak_alias(dummy, _init);

extern weak hidden void (*const __init_array_start)(void), (*const __init_array_end)(void);

static void dummy1(void *p) {}
weak_alias(dummy1, __init_ssp);

extern unsigned long __wasm_tp_storage[64];
extern _Thread_local unsigned long __wasm_thread_pointer;
int __init_tp(void *);

extern int32_t kernel_get_secure_exec(void)
	__attribute__((import_module("kernel"), import_name("kernel_get_secure_exec")));

static _Noreturn void secure_startup_failure(void)
{
	__syscall(SYS_exit_group, 127);
	for (;;) __asm__ ("" ::: "memory");
}

static void secure_standard_fds(void)
{
	for (int fd = 0; fd != 3; ++fd) {
		if (__syscall(SYS_fcntl, fd, F_GETFD) != -EBADF) continue;
		int opened = __syscall(SYS_openat, AT_FDCWD, "/dev/null", O_RDWR, 0);
		if (opened < 0) secure_startup_failure();
		if (opened != fd && __syscall(SYS_dup2, opened, fd) < 0)
			secure_startup_failure();
		if (opened != fd) __syscall(SYS_close, opened);
	}
}

/* The auxiliary vector a Linux kernel places after envp. Kandelo starts
 * processes without such a stack, so libc provides the entries whose values
 * are fixed for the platform. Programs read them through getauxval: LLVM, for
 * one, takes its page size from AT_PAGESZ. getauxval answers AT_SECURE from
 * libc.secure. */
static size_t kandelo_auxv[] = {
	AT_PAGESZ, 65536, /* one Wasm page; sysconf(_SC_PAGESIZE) agrees */
	AT_CLKTCK, 100,   /* sysconf(_SC_CLK_TCK) */
	AT_NULL, 0,
};

/* musl's static startup makes the stack size a program's link requested,
 * which `-z stack-size=` records in its PT_GNU_STACK header, the default for
 * new threads, up to DEFAULT_STACK_MAX (src/env/__init_tls.c). Kandelo
 * programs have no program headers. The SDK links the member defining
 * __kandelo_stack_size_requested only when the link requested a size, which
 * then is the main thread's stack. The SDK's own default main-thread stack is
 * not a request, so it leaves threads at musl's default, as on Linux. */
extern weak const char __kandelo_stack_size_requested;
extern unsigned char __stack_low[], __stack_high[];

static void init_default_thread_stack(void)
{
	size_t size = __stack_high - __stack_low;
	if (!&__kandelo_stack_size_requested) return;
	if (size > __default_stacksize)
		__default_stacksize = size < DEFAULT_STACK_MAX ? size : DEFAULT_STACK_MAX;
}

void __init_libc(char **envp, char *pn)
{
	size_t i;
	libc.secure = kernel_get_secure_exec() != 0;
	if (libc.secure) secure_standard_fds();
	__environ = envp;

	libc.auxv = kandelo_auxv;
	libc.page_size = kandelo_auxv[1];
	init_default_thread_stack();

	/* Set minimal TLS metrics so pthread_create's __copy_tls can
	 * correctly lay out struct pthread for new threads. LLVM Wasm TLS
	 * (_Thread_local) is handled separately by __wasm_init_tls; musl
	 * only needs to know how much space to reserve for struct pthread. */
	libc.tls_size = 2*sizeof(void *) + sizeof(struct pthread);
	libc.tls_align = _Alignof(struct pthread) > 4 ? _Alignof(struct pthread) : 4;

	if (!pn) pn = "";
	__progname = __progname_full = pn;
	for (i=0; pn[i]; i++) if (pn[i]=='/') __progname = pn+i+1;

	/* Initialize the thread pointer for the main thread.
	 * Set __wasm_thread_pointer to point at __wasm_tp_storage,
	 * then call __init_tp which sets self, locale, tid,
	 * libc.can_do_threads, etc. */
	__wasm_thread_pointer = (unsigned long)__wasm_tp_storage;
	__init_tp((void *)__wasm_tp_storage);
}

static void libc_start_init(void)
{
	/* Kandelo links process modules in reactor mode while retaining the
	 * exported _start entry. This leaves constructor ownership here, after
	 * __init_libc has installed environment and secure-startup state. */
	extern void __wasm_call_ctors(void);
	__wasm_call_ctors();
}

weak_alias(libc_start_init, __libc_start_init);

int __main_argc_argv(int, char **);
_Noreturn void __kandelo_run_main(int (*)(int,char **), int, char **);
_Noreturn void __kandelo_main_entry(int (*)(int,char **), int, char **);

/* WHY noinline and a direct call: upstream musl calls stage 2 through a
 * pointer laundered by an asm statement, a barrier against hoisting
 * application code or initializers above __init_libc. On Wasm that pointer
 * puts stage 2 in the indirect function table, and fork instrumentation must
 * then assume any indirect call of its type may re-enter main (see crt1.c).
 * noinline keeps stage 2 a separate body and the memory clobber keeps memory
 * accesses on their side of the call, which is the same barrier. */
static int libc_start_main_stage2(int (*)(int,char **), int, char **)
	__attribute__((noinline));

int __libc_start_main(int (*main)(int,char **), int argc, char **argv,
	void (*init_dummy)(), void(*fini_dummy)(), void(*ldso_dummy)())
{
	char **envp = argv+argc+1;

	__init_libc(envp, argv[0]);

	__asm__ ( "" : : : "memory" );
	return libc_start_main_stage2(main, argc, argv);
}

/* Kernel imports for fork child detection */
extern int32_t kernel_is_fork_child(void)
	__attribute__((import_module("kernel"), import_name("kernel_is_fork_child")));
extern int32_t kernel_apply_fork_fd_actions(void)
	__attribute__((import_module("kernel"), import_name("kernel_apply_fork_fd_actions")));
extern int32_t kernel_get_fork_exec_path(uint8_t *, uint32_t)
	__attribute__((import_module("kernel"), import_name("kernel_get_fork_exec_path")));
extern int32_t kernel_get_fork_exec_argc(void)
	__attribute__((import_module("kernel"), import_name("kernel_get_fork_exec_argc")));
extern int32_t kernel_get_fork_exec_argv(uint32_t, uint8_t *, uint32_t)
	__attribute__((import_module("kernel"), import_name("kernel_get_fork_exec_argv")));
extern int32_t kernel_clear_fork_exec(void)
	__attribute__((import_module("kernel"), import_name("kernel_clear_fork_exec")));
extern int32_t kernel_execve(const uint8_t *, uint32_t)
	__attribute__((import_module("kernel"), import_name("kernel_execve")));
extern _Noreturn void kernel_exit(int32_t)
	__attribute__((import_module("kernel"), import_name("kernel_exit")));

static _Noreturn void fork_child_exec(void)
{
	/* Apply saved fd actions (dup2, close) */
	kernel_apply_fork_fd_actions();

	/* Read saved exec path */
	uint8_t path_buf[4096];
	int32_t path_len = kernel_get_fork_exec_path(path_buf, sizeof(path_buf));
	if (path_len <= 0) {
		/* No exec path saved — exit with error */
		kernel_exit(127);
	}

	/* Push argv for the new program (handled by kernel during exec) */
	int32_t exec_argc = kernel_get_fork_exec_argc();
	if (exec_argc > 0) {
		/* The kernel will carry argv across exec via the serialized state */
		uint8_t arg_buf[4096];
		for (int32_t i = 0; i < exec_argc; i++) {
			int32_t arg_len = kernel_get_fork_exec_argv(i, arg_buf, sizeof(arg_buf));
			if (arg_len > 0) {
				extern int32_t kernel_push_argv(const uint8_t *, uint32_t)
					__attribute__((import_module("kernel"), import_name("kernel_push_argv")));
				if (kernel_push_argv(arg_buf, arg_len) < 0)
					kernel_exit(127);
			}
		}
	}

	/* Clear fork state before exec */
	kernel_clear_fork_exec();

	/* Call execve via kernel — this will replace the current program */
	int32_t ret = kernel_execve(path_buf, path_len);
	/* If exec fails, exit */
	(void)ret;
	kernel_exit(127);
}

static int libc_start_main_stage2(int (*main)(int,char **), int argc, char **argv)
{
	/* Check if we are a fork child that should exec instead of running main */
	if (kernel_is_fork_child()) {
		fork_child_exec();
		/* Not reached */
	}

	__kandelo_main_entry(main, argc, argv);
}

/* Run constructors, main and exit. A direct call of main, not through the
 * pointer crt1 used to pass: keeping main out of the indirect function table
 * lets fork instrumentation see that main is entered only from here (see
 * crt1.c). A non-null pointer (a foreign start routine) is still honoured. */
_Noreturn void __kandelo_run_main(int (*main)(int,char **), int argc, char **argv)
{
	__libc_start_init();
	if (main)
		exit(main(argc, argv));
	exit(__main_argc_argv(argc, argv));
}

/* The main thread's language-runtime entry. A C program runs
 * __kandelo_run_main directly. The SDK links a strong definition into
 * programs that link the C++ runtime (libc/glue/cxxrt_entry.cpp): it
 * catches a C++ exception that no handler caught and calls std::terminate.
 * WebAssembly exception handling has no search phase, so without that frame
 * the exception would leave the program instead. */
weak _Noreturn void __kandelo_main_entry(int (*main)(int,char **), int argc, char **argv)
{
	__kandelo_run_main(main, argc, argv);
}
