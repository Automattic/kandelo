/* A loop without system calls, which only the kernel's timer can end. */
#include <stdatomic.h>
#include <stdio.h>
#include <time.h>

/* WHY declared here: libc has it for PHP and names it in no header. */
void __wasm_posix_vm_interrupt_after(void *timed_out, void *vm_interrupt, long seconds);

static atomic_bool timed_out, vm_interrupt;

int main(void)
{
	struct timespec start, end;
	clock_gettime(CLOCK_MONOTONIC, &start);
	__wasm_posix_vm_interrupt_after(&timed_out, &vm_interrupt, 1);
	while (!atomic_load(&vm_interrupt));
	clock_gettime(CLOCK_MONOTONIC, &end);
	if (!atomic_load(&timed_out)) return puts("stopped without a reason"), 1;
	if (end.tv_sec * 1000000000LL + end.tv_nsec - start.tv_sec * 1000000000LL - start.tv_nsec < 1000000000LL)
		return puts("stopped too early"), 1;
	puts("INTERRUPT_AFTER_PASS");
	return 0;
}
