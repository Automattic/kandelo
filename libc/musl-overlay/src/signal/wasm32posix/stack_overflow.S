/*
 * Stackless entry for a failed linear-memory stack adjustment. The kernel
 * supplies a signal record only when the faulting task can enter its alternate
 * stack. Only then can we call the ordinary C signal dispatcher. It receives
 * the faulting window so that an exception leaving the handler can restore it.
 */

#include <bits/kandelo_stack_fault.h>

#if __SIZEOF_POINTER__ == 8
#define GP i64
#define GCONST i64.const
#define GLOAD i64.load
#define GADD i64.add
#define GAND i64.and
#define GEQZ i64.eqz
#else
#define GP i32
#define GCONST i32.const
#define GLOAD i32.load
#define GADD i32.add
#define GAND i32.and
#define GEQZ i32.eqz
#endif

	.globaltype	__stack_pointer, GP
	.globaltype	__channel_base, GP

	.globl	__stack_limit
	.globaltype	__stack_limit, GP
__stack_limit:

	.globl	__stack_base
	.globaltype	__stack_base, GP
__stack_base:

	.globl	__stack_check_suspend
	.globaltype	__stack_check_suspend, i32
__stack_check_suspend:

	.functype	KANDELO_STACK_FAULT_IMPORT (GP, i32, i32) -> (i32)
	.import_module	KANDELO_STACK_FAULT_IMPORT, KANDELO_STACK_FAULT_MODULE
	.functype	__kandelo_deliver_stack_fault (GP, GP) -> ()

	.globl	__kandelo_stack_overflow
	.type	__kandelo_stack_overflow,@function
__kandelo_stack_overflow:
	.functype	__kandelo_stack_overflow (GP) -> ()
	.local	GP, GP, GP, GP
	local.get	0
	i32.const	1
	i32.const	0
	call	KANDELO_STACK_FAULT_IMPORT
	if
		unreachable
	end_if

	global.get	__channel_base
	GLOAD	KANDELO_STACK_FAULT_ALT_SP
	local.tee	1
	GEQZ
	if
		unreachable
	end_if
	global.get	__channel_base
	GLOAD	KANDELO_STACK_FAULT_ALT_SIZE
	local.get	1
	GADD
	GCONST	-16
	GAND
	local.set	2
	global.get	__stack_limit
	local.set	3
	global.get	__stack_base
	local.set	4
	local.get	1
	global.set	__stack_limit
	local.get	2
	global.set	__stack_base
	local.get	2
	global.set	__stack_pointer
	local.get	3
	local.get	4
	call	__kandelo_deliver_stack_fault

	// A returning handler cannot retry a stack adjustment that still fails.
	local.get	0
	i32.const	0
	i32.const	0
	call	KANDELO_STACK_FAULT_IMPORT
	drop
	unreachable
	end_function
