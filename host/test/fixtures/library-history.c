/* A random history of dlopen, dlclose and fork in three threads.
 *
 *   library-history SEED ROUNDS
 *
 * In each round every thread gets one thing to do, and they do them at the same
 * time: open or close a library, fail to open one, fork, or call into all that
 * are open. Every answer has one right value. The program ends at the first
 * wrong one, and prints a sum of all errors otherwise, which is the same for the
 * same seed.
 *
 *   library-history exit CHILDREN
 *
 * Each child calls exit() while two of its threads open and close libraries.
 *
 *   library-history constructors ROUNDS
 *
 * In each round all threads open one library at once. Its constructor opens
 * another one and forks. Then all close it at once.
 *
 * Built with -DLIBRARY=n it is library n.
 */
#include <stdint.h>

#ifdef LIBRARY
#ifdef UNRESOLVED
extern int nobody_has_this(int);
int value(int x) { return nobody_has_this(x); }
#else
static int counted;
static _Thread_local int calls;
static int twice(int x) { return 2 * x + LIBRARY; }
int value(int x) { return x * (LIBRARY + 3) + LIBRARY; }
int count(void) { return ++counted; }
int thread_calls(void) { return ++calls; }
/* A function that only its address reaches: it needs a place in the table. */
int (*pick(void))(int) { return twice; }
#ifdef CONSTRUCTOR
#include <dlfcn.h>
#include <sys/wait.h>
#include <unistd.h>
static int constructed;
int constructions(void) { return constructed; }
__attribute__((constructor)) static void construct(void)
{
	void *handle = dlopen("/lib/history1.so", RTLD_NOW);
	int (*other)(int) = handle ? (int (*)(int))dlsym(handle, "value") : 0;
	if (!other || other(1) != 5) return;
	pid_t child = fork();
	/* The child has this library, which is not open yet, and the other one. */
	if (!child) _exit(other(1) == 5 && twice(1) == LIBRARY + 2 && dlclose(handle) == 0 ? 0 : 1);
	int status;
	if (child < 0 || waitpid(child, &status, 0) != child || status) return;
	if (dlclose(handle) == 0) constructed++;
}
#endif
#endif
#else

#include <dlfcn.h>
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

#define LIBRARIES 6
#define THREADS 3

enum { CALL, OPEN, CLOSE, FAIL, FORK, ACTIONS };

static struct library {
	void *handle;
	int (*value)(int), (*twice)(int);
	int (*count)(void), (*thread_calls)(void);
	int opened;     /* how often */
	int counted;
	int loaded;     /* how often it was loaded anew */
	int changing;   /* in this round */
} libraries[LIBRARIES];

/* What each thread has seen. */
static _Thread_local int my_calls[LIBRARIES], my_load[LIBRARIES];
static struct { int action, library; } turn[THREADS];
static pthread_barrier_t begin, end;
static pthread_mutex_t sum_lock = PTHREAD_MUTEX_INITIALIZER;
static uint32_t sum, state;
static int round_number, done;

static uint32_t next(void)
{
	state ^= state << 13;
	state ^= state >> 17;
	return state ^= state << 5;
}

#define CHECK(right) \
	do { if (!(right)) fail(#right, __LINE__); } while (0)

static void fail(const char *what, int line)
{
	const char *why = dlerror();
	printf("round %d, line %d: %s (%s)\n", round_number, line, what, why ? why : "no dlerror");
	fflush(stdout);
	_exit(1);
}

static void add(const char *error)
{
	uint32_t hash = 0;
	while (*error) hash = hash * 31 + (unsigned char)*error++;
	/* Threads add in any order. */
	pthread_mutex_lock(&sum_lock);
	sum += hash * 2654435761u;
	pthread_mutex_unlock(&sum_lock);
}

static void call(int number)
{
	struct library *library = &libraries[number];
	CHECK(library->value(round_number) == round_number * (number + 3) + number);
	CHECK(library->twice(round_number) == 2 * round_number + number);
	if (my_load[number] != library->loaded) {
		my_load[number] = library->loaded;
		my_calls[number] = 0;
	}
	CHECK(library->thread_calls() == ++my_calls[number]);
}

static void call_all(void)
{
	for (int i = 0; i < LIBRARIES; i++)
		if (libraries[i].opened && !libraries[i].changing) call(i);
}

static void open_library(int number)
{
	struct library *library = &libraries[number];
	char path[32];
	snprintf(path, sizeof path, "/lib/history%d.so", number);
	void *handle = dlopen(path, number % 2 ? RTLD_NOW : RTLD_NOW | RTLD_GLOBAL);
	CHECK(handle);
	if (library->opened++) {
		CHECK(handle == library->handle);
		return;
	}
	library->handle = handle;
	library->value = (int (*)(int))dlsym(handle, "value");
	library->count = (int (*)(void))dlsym(handle, "count");
	library->thread_calls = (int (*)(void))dlsym(handle, "thread_calls");
	int (*(*pick)(void))(int) = (int (*(*)(void))(int))dlsym(handle, "pick");
	CHECK(library->value && library->count && library->thread_calls && pick);
	library->twice = pick();
	library->counted = 0;
	library->loaded++;
	CHECK(library->count() == ++library->counted);
	call(number);
}

static void close_library(int number)
{
	struct library *library = &libraries[number];
	call(number);
	CHECK(library->count() == ++library->counted);
	CHECK(dlclose(library->handle) == 0);
	library->opened--;
}

/* Of three that cannot be opened, the last fails when it is already mapped. */
static void fail_to_open(int number)
{
	static const char *const paths[] = {"/lib/nothing.so", "/lib/text.so", "/lib/unresolved.so"};
	CHECK(!dlopen(paths[number % 3], RTLD_NOW));
	const char *error = dlerror();
	CHECK(error);
	add(error);
}

/* What a child finds, changes and passes on. */
static void in_child(int number, int more)
{
	call_all();
	for (int step = 0; step < 2; step++) {
		number = (number + 1) % LIBRARIES;
		if (libraries[number].changing) continue;
		if (libraries[number].opened) close_library(number);
		else open_library(number);
		fail_to_open(number);
		call_all();
	}
	if (more) {
		pid_t child = fork();
		CHECK(child >= 0);
		if (!child) {
			in_child(number, 0);
			_exit(0);
		}
		int status;
		CHECK(waitpid(child, &status, 0) == child && status == 0);
	}
	call_all();
}

static void act(int thread)
{
	int number = turn[thread].library;
	switch (turn[thread].action) {
	case CALL: call_all(); break;
	case OPEN: open_library(number); break;
	case CLOSE: close_library(number); break;
	case FAIL: fail_to_open(number); break;
	case FORK: {
		pid_t child = fork();
		CHECK(child >= 0);
		if (!child) {
			in_child(number, round_number % 2);
			_exit(0);
		}
		int status;
		CHECK(waitpid(child, &status, 0) == child && status == 0);
		call_all();
	}
	}
}

static void *worker(void *argument)
{
	int thread = (int)(intptr_t)argument;
	for (;;) {
		pthread_barrier_wait(&begin);
		if (done) return 0;
		act(thread);
		pthread_barrier_wait(&end);
	}
}

static void *open_and_close(void *argument)
{
	int number = (int)(intptr_t)argument;
	for (int i = 0;; i++) {
		open_library(number);
		close_library(number);
		if (i == 1) pthread_barrier_wait(&begin);
	}
}

static void *open_at_once(void *argument)
{
	int rounds = (int)(intptr_t)argument;
	for (int i = 0; i < rounds; i++) {
		pthread_barrier_wait(&begin);
		void *handle = dlopen("/lib/constructor.so", RTLD_NOW);
		CHECK(handle);
		int (*constructions)(void) = (int (*)(void))dlsym(handle, "constructions");
		int (*value)(int) = (int (*)(int))dlsym(handle, "value");
		/* Whoever comes second waits until the constructor has run. */
		CHECK(constructions && constructions() == 1 && value(2) == 2 * 11 + 8);
		pthread_barrier_wait(&end);
		CHECK(dlclose(handle) == 0);
	}
	return 0;
}

static int open_with_constructors(int rounds)
{
	pthread_t threads[THREADS];
	pthread_barrier_init(&begin, 0, THREADS);
	pthread_barrier_init(&end, 0, THREADS);
	for (int i = 1; i < THREADS; i++)
		CHECK(pthread_create(&threads[i], 0, open_at_once, (void *)(intptr_t)rounds) == 0);
	open_at_once((void *)(intptr_t)rounds);
	for (int i = 1; i < THREADS; i++) pthread_join(threads[i], 0);
	/* No library is left open. */
	CHECK(!dlopen("/lib/history1.so", RTLD_NOW | RTLD_NOLOAD) && !dlopen("/lib/constructor.so", RTLD_NOW | RTLD_NOLOAD));
	printf("%d rounds of constructors\n", rounds);
	return 0;
}

static int exit_while_loading(int children)
{
	pthread_barrier_init(&begin, 0, THREADS);
	for (int i = 0; i < children; i++) {
		pid_t child = fork();
		CHECK(child >= 0);
		if (!child) {
			pthread_t thread;
			for (int number = 1; number < THREADS; number++)
				if (pthread_create(&thread, 0, open_and_close, (void *)(intptr_t)number)) _exit(3);
			/* Both are at it. */
			pthread_barrier_wait(&begin);
			exit(0);
		}
		int status;
		CHECK(waitpid(child, &status, 0) == child && status == 0);
	}
	printf("%d children\n", children);
	return 0;
}

int main(int argc, char **argv)
{
	pthread_t threads[THREADS];
	if (argc != 3) return 2;
	if (!strcmp(argv[1], "exit")) return exit_while_loading(atoi(argv[2]));
	if (!strcmp(argv[1], "constructors")) return open_with_constructors(atoi(argv[2]));
	state = strtoul(argv[1], 0, 10) * 2654435769u | 1;
	int rounds = atoi(argv[2]);
	pthread_barrier_init(&begin, 0, THREADS);
	pthread_barrier_init(&end, 0, THREADS);
	for (int i = 1; i < THREADS; i++)
		if (pthread_create(&threads[i], 0, worker, (void *)(intptr_t)i)) return 3;
	for (round_number = 1; round_number <= rounds; round_number++) {
		for (int i = 0; i < LIBRARIES; i++) libraries[i].changing = 0;
		for (int i = 0; i < THREADS; i++) {
			int action = next() % ACTIONS, number = next() % LIBRARIES;
			if (action == OPEN || action == CLOSE) {
				if (libraries[number].changing) action = CALL;
				else if (!libraries[number].opened) action = OPEN;
				if (action != CALL) libraries[number].changing = 1;
			}
			turn[i].action = action;
			turn[i].library = number;
		}
		pthread_barrier_wait(&begin);
		act(0);
		pthread_barrier_wait(&end);
	}
	done = 1;
	pthread_barrier_wait(&begin);
	for (int i = 1; i < THREADS; i++) pthread_join(threads[i], 0);
	printf("%d rounds, %08x\n", rounds, (unsigned)sum);
	return 0;
}
#endif
