/*
 * What __kandelo_thread_start (the assembly beside this file) does once C code
 * can run: the thread has its stack and its thread-local variables.
 */

#include <stdint.h>

extern _Thread_local unsigned long __wasm_thread_pointer;
extern __attribute__((weak)) const unsigned char __start_kandelo_dynlink[];
extern __attribute__((weak)) void __kandelo_set_got(void);

int __kandelo_run_thread(int (*function)(void *), void *argument, uintptr_t thread_pointer)
{
	__wasm_thread_pointer = thread_pointer;
	/* This Worker's instance has its own copies of the addresses a program
	 * linked against shared libraries reads from globals. */
	if (__start_kandelo_dynlink) __kandelo_set_got();
	return function(argument);
}
