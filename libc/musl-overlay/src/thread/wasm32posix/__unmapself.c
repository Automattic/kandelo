#include <limits.h>
#include "pthread_impl.h"
#include "syscall.h"

#if __SIZEOF_POINTER__ == 8
#define WASM_PTR "i64"
#else
#define WASM_PTR "i32"
#endif

__asm__(".globaltype __stack_limit, " WASM_PTR "\n"
        ".globaltype __stack_base, " WASM_PTR "\n"
        ".globaltype __stack_pointer, " WASM_PTR "\n");

/* pthread_exit holds the thread-list lock until SYS_exit clears it. Thus
 * detached threads in the same process can take turns using this stack. */
static _Alignas(16) unsigned char exit_stack[PTHREAD_STACK_MIN];

__attribute__((used, noinline)) static void unmap_and_exit(void *base, size_t size)
{
    __syscall(SYS_munmap, base, size);
    __syscall(SYS_exit, 0);
    __builtin_unreachable();
}

void __unmapself(void *base, size_t size)
{
    /* Publish the new bounds before changing the checked shadow-stack
     * pointer. Keep the arguments in Wasm locals across the switch and
     * enter a fresh C frame for the channel syscalls. */
    __asm__ volatile(
        "local.get %0\nglobal.set __stack_limit\n"
        "local.get %1\nglobal.set __stack_base\n"
        "local.get %1\nglobal.set __stack_pointer\n"
        "local.get %2\nlocal.get %3\ncall unmap_and_exit\nunreachable"
        :: "r"(exit_stack), "r"(exit_stack + sizeof exit_stack),
           "r"(base), "r"(size) : "memory");
    __builtin_unreachable();
}
