/*
 * The end of a detached thread: give back its stack, then exit. Assembly,
 * because C code keeps some of its variables on that stack. The two calls
 * use only the thread's channel, which stays until its Worker is gone.
 *
 * All signals are blocked here, so the first call leaves no handler to run.
 */

#include <bits/kandelo_channel_asm.h>
#include <bits/syscall.h>

#if __SIZEOF_POINTER__ == 8
#define GP i64
#define AS_ARGUMENT
#else
#define GP i32
#define AS_ARGUMENT i64.extend_i32_s
#endif

	.globaltype	__channel_base, GP

	.functype	KANDELO_SUBMIT_IMPORT (GP, i32, i32) -> (i32)
	.import_module	KANDELO_SUBMIT_IMPORT, KANDELO_SUBMIT_MODULE
	.functype	kernel_exit (i32) -> ()
	.import_module	kernel_exit, "kernel"

	.hidden	__unmapself
	.globl	__unmapself
	.type	__unmapself,@function
__unmapself:
	.functype	__unmapself (GP, GP) -> ()
	.local	GP
	global.get	__channel_base
	local.tee	2
	i32.const	__NR_munmap
	i32.store	KANDELO_CHANNEL_SYSCALL
	local.get	2
	local.get	0
	AS_ARGUMENT
	i64.store	KANDELO_CHANNEL_ARG0
	local.get	2
	local.get	1
	AS_ARGUMENT
	i64.store	KANDELO_CHANNEL_ARG1
	local.get	2
	i32.const	0
	i32.store	KANDELO_CHANNEL_REQUEST_FLAGS
	local.get	2
	i32.const	0
	i32.const	0
	call	KANDELO_SUBMIT_IMPORT
	drop
	local.get	2
	i32.const	0
	i32.atomic.store	KANDELO_CHANNEL_STATUS
	i32.const	0
	call	kernel_exit
	unreachable
	end_function
