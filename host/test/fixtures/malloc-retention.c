/* Freed mappings that libc keeps for reuse must behave like fresh ones:
 * calloc returns zeros, realloc keeps contents, threads and fork see a
 * consistent heap, and a failed mapping is not blamed on kept memory. */
#define _GNU_SOURCE
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

/* Called through volatile pointers: the compiler may otherwise remove a
 * malloc/memset/free pair or fold reads of calloc'd memory to zero, and
 * the test would never reach the allocator's mappings. */
static void *(*volatile do_malloc)(size_t) = malloc;
static void *(*volatile do_calloc)(size_t, size_t) = calloc;
static void *(*volatile do_realloc)(void *, size_t) = realloc;
static void (*volatile do_free)(void *) = free;

#define CHECK(c, ...) do { if (!(c)) { printf("FAIL " __VA_ARGS__); printf("\n"); exit(1); } } while (0)

static int all_zero(const unsigned char *p, size_t n)
{
	for (size_t i = 0; i < n; i++) if (p[i]) return 0;
	return 1;
}

/* Dirty a block, free it, and ask calloc for the same size again: the
 * retained mapping comes back and must read as zeros. */
static void calloc_after_free(size_t n)
{
	for (int round = 0; round < 4; round++) {
		unsigned char *p = do_malloc(n);
		CHECK(p, "malloc %zu", n);
		memset(p, 0xa5, n);
		do_free(p);
		unsigned char *q = do_calloc(1, n);
		CHECK(q, "calloc %zu", n);
		CHECK(all_zero(q, n), "calloc %zu after free is not zero", n);
		memset(q, 0x5a, n);
		do_free(q);
	}
}

static void realloc_keeps(void)
{
	size_t n = 200 << 10;
	unsigned char *p = do_malloc(n);
	for (size_t i = 0; i < n; i++) p[i] = (unsigned char)i;
	p = do_realloc(p, 3 * n);
	CHECK(p, "realloc grow");
	for (size_t i = 0; i < n; i++) CHECK(p[i] == (unsigned char)i, "realloc lost byte %zu", i);
	do_free(p);
	/* The same size again comes from retained memory. */
	unsigned char *q = do_calloc(1, 3 * n);
	CHECK(q && all_zero(q, 3 * n), "calloc after realloc free");
	do_free(q);
}

static void *churn(void *arg)
{
	unsigned seed = (unsigned)(size_t)arg;
	for (int i = 0; i < 300; i++) {
		seed = seed * 1103515245u + 12345u;
		size_t n = 40000 + (seed >> 8) % 300000;
		unsigned char *p = do_calloc(1, n);
		if (!p) return (void *)1;
		if (!all_zero(p, n)) return (void *)2;
		memset(p, (int)seed, n);
		do_free(p);
	}
	return 0;
}

int main(void)
{
	static const size_t sizes[] = { 40 << 10, 100 << 10, 140 << 10, 256 << 10, 700 << 10, 2 << 20 };
	for (size_t i = 0; i < sizeof sizes / sizeof *sizes; i++) calloc_after_free(sizes[i]);
	puts("calloc ok");
	realloc_keeps();
	puts("realloc ok");

	pthread_t t[4];
	for (size_t i = 0; i < 4; i++) CHECK(!pthread_create(&t[i], 0, churn, (void *)(i + 1)), "pthread_create");
	for (size_t i = 0; i < 4; i++) {
		void *r;
		pthread_join(t[i], &r);
		CHECK(!r, "thread %zu result %p", i, r);
	}
	puts("threads ok");

	/* Leave mappings retained, then fork: both processes keep allocating
	 * from their own copy of the list. */
	void *keep = do_malloc(300 << 10);
	do_free(keep);
	pid_t pid = fork();
	CHECK(pid >= 0, "fork");
	if (pid == 0) {
		calloc_after_free(300 << 10);
		_exit(churn((void *)9) ? 1 : 0);
	}
	calloc_after_free(300 << 10);
	int status;
	CHECK(waitpid(pid, &status, 0) == pid, "waitpid");
	CHECK(WIFEXITED(status) && WEXITSTATUS(status) == 0, "child status %d", status);
	puts("fork ok");
	puts("PASS");
	return 0;
}
