/*
 * A vfork child runs in its parent's memory, and so do the parent's other
 * threads meanwhile. Whoever of them maps memory must get a place that nobody
 * else has, and what the child mapped must still be there when it is gone:
 * the heap that both use may be in it.
 *
 * The child and a thread take turns, so each step is certain and needs no luck.
 */
#include <pthread.h>
#include <stdatomic.h>
#include <stdio.h>
#include <sched.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

#define SIZE 65536
#define FORKS 20

static _Atomic int turn;
static char *of_child, *of_thread, *later_of_child, *shared;
static atomic_int stop;

static void wait_turn(int wanted)
{
	int now;
	while ((now = atomic_load(&turn)) < wanted) syscall(SYS_futex, &turn, 0 /* FUTEX_WAIT */, now, 0);
}

static void end_turn(void)
{
	atomic_fetch_add(&turn, 1);
	syscall(SYS_futex, &turn, 1 /* FUTEX_WAKE */, 2);
}

static char *map(int sharing, char value)
{
	char *at = mmap(0, SIZE, PROT_READ | PROT_WRITE, sharing | MAP_ANONYMOUS, -1, 0);
	return at == MAP_FAILED ? 0 : memset(at, value, SIZE);
}

static int holds(const char *at, char value)
{
	for (int i = 0; at && i < SIZE; i++)
		if (at[i] != value) return 0;
	return at != 0;
}

static int fail(const char *what)
{
	printf("FAIL: %s\n", what);
	return 1;
}

static void *map_in_turn(void *unused)
{
	wait_turn(1);
	of_thread = map(MAP_PRIVATE, 't');
	end_turn();
	return 0;
}

static int turns(void)
{
	pthread_t thread;
	int status;
	if (pthread_create(&thread, 0, map_in_turn, 0)) return fail("pthread_create");
	pid_t pid = vfork();
	if (!pid) {
		of_child = map(MAP_PRIVATE, 'c');
		end_turn();
		wait_turn(2);
		later_of_child = map(MAP_PRIVATE, 'l');
		shared = map(MAP_SHARED, 's');
		_exit(0);
	}
	if (pid < 0 || waitpid(pid, &status, 0) != pid || status) return fail("the vfork child");
	if (pthread_join(thread, 0)) return fail("pthread_join");
	if (of_thread == of_child) return fail("a thread got the place of the vfork child");
	if (later_of_child == of_thread) return fail("the vfork child got the place of a thread");
	char *next = map(MAP_PRIVATE, 'n');
	if (next == of_child || next == later_of_child || next == shared) return fail("the parent got a place that the vfork child left mapped");
	if (!holds(of_child, 'c') || !holds(of_thread, 't') || !holds(later_of_child, 'l') || !holds(shared, 's') || !holds(next, 'n'))
		return fail("somebody wrote over a mapping");
	/* What it mapped as shared, the parent shares with its next children. */
	if (!(pid = fork())) {
		shared[0] = 'x';
		_exit(0);
	}
	if (pid < 0 || waitpid(pid, &status, 0) != pid || status) return fail("the forked child");
	if (shared[0] != 'x') return fail("the mapping of the vfork child is not shared");
	return munmap(of_child, SIZE) || munmap(shared, SIZE) ? fail("munmap") : 0;
}

/* fork() maps memory for the stack that the child goes on with. */
static void *map_always(void *value)
{
	while (!atomic_load(&stop)) {
		char *at = map(MAP_PRIVATE, *(char *)value);
		if (!holds(at, *(char *)value) || munmap(at, SIZE)) return "failed";
	}
	return 0;
}

static int forks(void)
{
	pthread_t threads[2];
	char values[2] = "ab";
	void *failed = 0, *result;
	int status, bad = 0;
	for (int i = 0; i < 2; i++)
		if (pthread_create(&threads[i], 0, map_always, &values[i])) return fail("pthread_create");
	for (int i = 0; i < FORKS && !bad; i++) {
		pid_t pid = vfork();
		if (!pid) {
			pid_t own = fork();
			if (!own) _exit(0);
			int ended;
			_exit(own < 0 || waitpid(own, &ended, 0) != own || ended);
		}
		bad = pid < 0 || waitpid(pid, &status, 0) != pid || status;
	}
	atomic_store(&stop, 1);
	for (int i = 0; i < 2; i++) {
		pthread_join(threads[i], &result);
		if (result) failed = result;
	}
	if (bad) return fail("fork() in a vfork child beside threads that map memory");
	return failed ? fail("a thread's mapping was written over") : 0;
}

/* Another thread of the parent runs a program while the child is still there.
 * The new program has the parent's process ID and a memory of its own; the old
 * memory is the child's. */
static char *self;
static int go[2], report[2];

static void *run_program(void *unused)
{
	char fds[2][12];
	wait_turn(1);
	snprintf(fds[0], sizeof fds[0], "%d", go[1]);
	snprintf(fds[1], sizeof fds[1], "%d", report[0]);
	execl(self, self, fds[0], fds[1], (char *)0);
	return 0;
}

static int parent_goes_first(void)
{
	pthread_t thread;
	atomic_store(&turn, 0);
	if (pipe(go) || pipe(report) || pthread_create(&thread, 0, run_program, 0)) return fail("setup");
	pid_t pid = vfork();
	if (!pid) {
		char told;
		int status;
		end_turn();
		if (read(go[0], &told, 1) != 1) _exit(1);
		char *at = map(MAP_SHARED, 'c');
		pid_t own = fork();
		if (!own) {
			at[0] = 'x';
			_exit(0);
		}
		told = own > 0 && waitpid(own, &status, 0) == own && !status && at[0] == 'x' && at[1] == 'c' ? 'y' : 'n';
		_exit(write(report[1], &told, 1) != 1);
	}
	return fail(pid < 0 ? "vfork" : "exec beside a vfork child");
}

static int new_program(int go, int report)
{
	char told = 'g';
	int status;
	char *at = map(MAP_PRIVATE, 'n');
	for (int i = 0; i < 15; i++)
		if (map(MAP_PRIVATE, 'n') != at + (i + 1) * SIZE) return fail("the first mappings are not beside each other");
	if (write(go, &told, 1) != 1 || read(report, &told, 1) != 1) return fail("the vfork child is gone");
	if (told != 'y') return fail("the vfork child cannot share memory with a child of its own");
	if (wait(&status) < 0 || status) return fail("the end of the vfork child");
	for (int i = 0; i < 16; i++)
		if (!holds(at + i * SIZE, 'n')) return fail("the vfork child wrote to the new program's memory");
	puts("PASS");
	return 0;
}

int main(int argc, char **argv)
{
	if (argc == 3) return new_program(atoi(argv[1]), atoi(argv[2]));
	if (argc == 2) {
		self = argv[1];
		return parent_goes_first();
	}
	if (turns() || forks()) return 1;
	puts("PASS");
	return 0;
}
