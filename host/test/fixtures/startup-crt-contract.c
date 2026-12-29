/* crt1.c on the build machine, with a kernel that this file plays. */
#include <setjmp.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>

static jmp_buf failure_jump;
static _Noreturn void test_trap(void) { longjmp(failure_jump, 1); }
static long test_syscall(int, void *, long);
static void *test_mmap(void *, size_t, int, int, int, off_t);

#define _start test_start
#define _start_c test_start_c
#define __libc_start_main test_libc_start_main
#define __main_argc_argv test_main_argc_argv
#define _init test_init
#define _fini test_fini
#define mmap test_mmap
#define SYS_startup 417
#define __syscall(number, address, capacity) test_syscall(number, (void *)(address), capacity)
#define __builtin_trap() test_trap()

#include "../../../libc/musl-overlay/crt/crt1.c"

/* What the kernel has: argc, argv, 0, environ, 0, an empty auxiliary vector. */
static char *const block[] = { (char *)2, "program", "argument", 0, "FIRST=value", 0, 0, 0 };
static size_t mapped, asked;
static int fail_allocation, fail_second, started;
static void *mapping;

static long test_syscall(int number, void *address, long capacity)
{
	if (number != 417) return -38;
	if (fail_second && address) return -14;
	if (capacity >= (long)sizeof block) memcpy(address, block, sizeof block);
	else asked++;
	return sizeof block;
}

static void *test_mmap(void *address, size_t length, int protection, int flags, int fd, off_t offset)
{
	if (fail_allocation) return MAP_FAILED;
	mapped = length;
	return mapping = malloc(length);
}

int test_main_argc_argv(int argc, char **argv) { return 0; }
void test_init(void) {}
void test_fini(void) {}

int test_libc_start_main(int (*main_function)(int, char **), int argc, char **argv,
	void (*init_function)(void), void (*fini_function)(void), void (*loader_fini)(void))
{
	started = argc == 2 && !strcmp(argv[0], "program") && !strcmp(argv[1], "argument")
		&& !argv[2] && !strcmp(argv[3], "FIRST=value");
	return 0;
}

static int starts(void)
{
	started = 0;
	mapping = 0;
	if (!setjmp(failure_jump)) test_start();
	free(mapping);
	return started;
}

int main(void)
{
	if (!starts() || mapped != sizeof block || asked != 1) return puts("it did not start"), 1;
	/* A program that lacks some of it must not run. */
	fail_allocation = 1;
	if (starts()) return puts("it started without memory"), 1;
	fail_allocation = 0;
	fail_second = 1;
	if (starts()) return puts("it started without its arguments"), 1;
	puts("startup-crt-contract: ok");
	return 0;
}
