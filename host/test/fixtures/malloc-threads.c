/* Threads that allocate, and free what others allocated: malloc keeps free
 * memory for each thread (libc/musl-overlay/src/malloc/mallocng/thread_cache.c). */
#define _GNU_SOURCE
#include <malloc.h>
#include <pthread.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

/* Slots that any thread fills, checks and frees. */
enum { SLOTS = 512, THREADS = 6 };
static struct { pthread_mutex_t lock; unsigned char *at; size_t size; unsigned char mark; } slots[SLOTS];
static int rounds;

static void fail(const char *what) { printf("FAIL %s\n", what); exit(1); }

static void *mix(void *seed)
{
	unsigned s = (unsigned)(uintptr_t)seed * 7919 + 1;
	for (int i = 0; i < rounds; i++) {
		s = s * 1103515245 + 12345;
		int k = (s >> 16) % SLOTS;
		size_t size = (s >> 8) % ((s & 0x70000000) ? 300 : 20000);
		pthread_mutex_lock(&slots[k].lock);
		unsigned char *p = slots[k].at;
		size_t had = slots[k].size;
		for (size_t j = 0; j < had; j++) if (p[j] != slots[k].mark) fail("contents");
		int how = (s >> 4) & 3;
		if (how == 0) {
			p = realloc(p, size + 1);
			for (size_t j = 0; j < had && j <= size; j++) if (p[j] != slots[k].mark) fail("realloc contents");
		} else {
			free(p);
			if (how == 1) {
				p = calloc(1, size + 1);
				for (size_t j = 0; j <= size; j++) if (p[j]) fail("calloc is not zero");
			} else if (how == 2) {
				size_t align = 16u << ((s >> 6) & 7);
				p = aligned_alloc(align, size + 1);
				if ((uintptr_t)p & (align - 1)) fail("alignment");
			} else p = malloc(size + 1);
		}
		if (!p || malloc_usable_size(p) != size + 1) fail("usable size");
		slots[k].at = p;
		slots[k].size = size + 1;
		memset(p, slots[k].mark = (unsigned char)i, size + 1);
		pthread_mutex_unlock(&slots[k].lock);
	}
	return 0;
}

static void *forks(void *unused)
{
	void *kept = malloc(40);
	free(malloc(40));
	pid_t child = fork();
	if (!child) {
		for (int i = 0; i < 2000; i++) free(malloc(i % 600));
		free(kept);
		_exit(7);
	}
	int status;
	if (waitpid(child, &status, 0) != child || !WIFEXITED(status) || WEXITSTATUS(status) != 7) fail("fork");
	free(kept);
	return unused;
}

static void *short_lived(void *unused)
{
	void *p[100];
	for (int i = 0; i < 100; i++) p[i] = malloc(200);
	for (int i = 0; i < 100; i++) free(p[i]);
	return unused;
}

static void *twice(void *big) { volatile size_t n = big ? 3000 : 24; void *volatile p = malloc(n); free(p); free(p); return 0; }
static void *past_end(void *unused) { volatile size_t n = 28; char *volatile p = malloc(n); p[n] = 1; free(p); return unused; }

static void crashes(const char *what, void *(*body)(void *), void *arg)
{
	pid_t child = fork();
	if (!child) {
		pthread_t t;
		pthread_create(&t, 0, body, arg);
		pthread_join(t, 0);
		_exit(0);
	}
	int status;
	waitpid(child, &status, 0);
	if (!WIFSIGNALED(status)) fail(what);
}

static unsigned long memory(void)
{
	unsigned long from, to, total = 0;
	FILE *f = fopen("/proc/self/maps", "r");
	if (!f) fail("maps");
	while (fscanf(f, "%lx-%lx%*[^\n]", &from, &to) == 2) total += to - from;
	fclose(f);
	if (!total) fail("maps are empty");
	return total;
}

int main(int argc, char **argv)
{
	rounds = argc > 1 ? atoi(argv[1]) : 100000;
	pthread_t t[THREADS];
	for (int i = 0; i < SLOTS; i++) pthread_mutex_init(&slots[i].lock, 0);
	for (long i = 0; i < THREADS; i++) if (pthread_create(&t[i], 0, mix, (void *)(i + 1))) fail("thread");
	for (int i = 0; i < THREADS; i++) pthread_join(t[i], 0);
	for (int i = 0; i < SLOTS; i++) free(slots[i].at);
	puts("mix ok");
	pthread_create(&t[0], 0, forks, 0);
	pthread_join(t[0], 0);
	puts("fork ok");
	/* The first threads get what the process keeps for later ones. */
	unsigned long before = 0;
	for (int i = 0; i < 200; i++) {
		if (i == 20) before = memory();
		pthread_create(&t[0], 0, short_lived, 0);
		pthread_join(t[0], 0);
	}
	if (memory() > before) fail("threads left memory behind");
	puts("exit ok");
	crashes("double free", twice, 0);
	crashes("large double free", twice, (void *)1);
	crashes("write past the end", past_end, 0);
	puts("all ok");
	return 0;
}
