/* Many processes and threads that capture their own stack: more than the
 * number of Wasm memories that Chromium can hold (about 120).
 *
 *   stack-capture-many after N      N children, one after the other
 *   stack-capture-many together N   N children that all live at the end
 *   stack-capture-many threads N    N threads that all live at the end
 */
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

__attribute__((import_module("kandelo.stack.v2"), import_name("__kandelo_stack_capture_v2")))
int stack_capture(void *packet, unsigned capacity, unsigned maximum_frames);

struct frame { unsigned function, flags; unsigned long long pc; unsigned line, column, name, file; };

/* Whether a frame has this function's name and is of a known module. */
__attribute__((noinline)) static int captures_its_stack(void)
{
	_Alignas(8) char packet[8192];
	int length = stack_capture(packet, sizeof packet, 32);
	unsigned count;
	if (length < 48 || memcmp(packet, "KSTK", 4)) return 0;
	memcpy(&count, packet + 8, 4);
	for (int at = 48; count--; ) {
		struct frame frame;
		memcpy(&frame, packet + at, sizeof frame);
		at += sizeof frame;
		if ((frame.flags & 8) && frame.name == strlen(__func__) && !memcmp(packet + at, __func__, frame.name))
			return 1;
		at += frame.name + frame.file;
	}
	return 0;
}

static pthread_barrier_t captured;

static void *thread(void *unused)
{
	int right = captures_its_stack();
	pthread_barrier_wait(&captured);
	return right ? &captured : NULL;
}

static int reap(int children)
{
	int right = 0, status;
	while (children--)
		if (wait(&status) > 0 && WIFEXITED(status) && !WEXITSTATUS(status)) right++;
	return right;
}

int main(int argc, char **argv)
{
	int count = argc == 3 ? atoi(argv[2]) : 0, right = 0;
	if (!count) return 2;
	if (!strcmp(argv[1], "threads")) {
		pthread_t *threads = calloc(count, sizeof *threads);
		void *result;
		pthread_barrier_init(&captured, NULL, count);
		for (int i = 0; i < count; i++)
			if (pthread_create(&threads[i], NULL, thread, NULL)) return perror("pthread_create"), 1;
		for (int i = 0; i < count; i++) right += !pthread_join(threads[i], &result) && result;
	} else {
		int together = !strcmp(argv[1], "together"), ready[2], go[2];
		char byte = 0;
		if (pipe(ready) || pipe(go)) return perror("pipe"), 1;
		for (int i = 0; i < count; i++) {
			pid_t child = fork();
			if (child < 0) return perror("fork"), 1;
			if (!child) {
				int captured = captures_its_stack();
				close(go[1]);
				if (write(ready[1], &byte, 1) != 1) _exit(3);
				if (together) read(go[0], &byte, 1);
				_exit(!captured);
			}
			if (!together) right += reap(1);
		}
		if (together) {
			for (int i = 0; i < count; i++)
				if (read(ready[0], &byte, 1) != 1) return perror("read"), 1;
			close(go[1]);
			right = reap(count);
		}
	}
	printf("%s: %d of %d\n", argv[1], right, count);
	return right != count;
}
