# The libc symbols the shadow-stack guard checks against, for a freestanding
# fixture. A zero __stack_base leaves the window unpublished, so the checks
# never fire; they only move code.
	.globl	__stack_limit
	.globaltype	__stack_limit, i32
__stack_limit:

	.globl	__stack_base
	.globaltype	__stack_base, i32
__stack_base:

	.globl	__stack_check_suspend
	.globaltype	__stack_check_suspend, i32
__stack_check_suspend:

	.globl	__kandelo_stack_overflow
	.type	__kandelo_stack_overflow,@function
__kandelo_stack_overflow:
	.functype	__kandelo_stack_overflow (i32) -> ()
	unreachable
	end_function
