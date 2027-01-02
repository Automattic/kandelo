/*
 * Set two flags of a language runtime after some seconds.
 *
 * A signal reaches a program only when it makes a system call, so none ends a
 * loop that makes no call. A runtime whose interpreter looks at a flag on
 * every turn can still stop there: the kernel sets the flag (PHP's
 * max_execution_time). Zero or less stops the timer. A process has one.
 */
#include "syscall.h"

void __wasm_posix_vm_interrupt_after(void *timed_out, void *vm_interrupt, long seconds)
{
	__syscall(SYS_interrupt_after, timed_out, vm_interrupt, seconds);
}
