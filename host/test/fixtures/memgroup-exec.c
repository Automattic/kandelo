/*
 * Guest side of host/node/test/memgroup-exec.test.ts: what kandelo-memgroup does.
 * Create or open a memory group, make it this process's exec memory group,
 * and exec the target program.
 *
 *   memgroup-exec new <name> <program> [args...]
 *   memgroup-exec join <name> <program> [args...]
 *   memgroup-exec spawn <name> <program> [args...]   (posix_spawn instead of exec)
 */
#include <errno.h>
#include <spawn.h>
#include <stdio.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

#include <kandelo/memgroup.h>

extern char **environ;

int main(int argc, char **argv)
{
	if (argc < 4) return 2;
	int fd;
	if (strcmp(argv[1], "join") == 0) {
		struct memgroup_open request = { .rights = MEMGROUP_RIGHT_JOIN, .fd_flags = MEMGROUP_CLOEXEC };
		strncpy(request.name, argv[2], MEMGROUP_NAME_MAX);
		fd = __kandelo_memgroup_v1(&request, sizeof request, MEMGROUP_OP_OPEN);
	} else {
		struct memgroup_create request = {
			.memory_bytes = 32u << 20, .mode = 0700, .fd_flags = MEMGROUP_CLOEXEC,
		};
		strncpy(request.name, argv[2], MEMGROUP_NAME_MAX);
		fd = __kandelo_memgroup_v1(&request, sizeof request, MEMGROUP_OP_CREATE);
	}
	if (fd < 0) {
		printf("group errno=%d\n", -fd);
		return 1;
	}
	struct memgroup_set_exec set_exec = { .fd = fd };
	int r = __kandelo_memgroup_v1(&set_exec, sizeof set_exec, MEMGROUP_OP_SET_EXEC);
	if (r < 0) {
		printf("set-exec errno=%d\n", -r);
		return 1;
	}
	printf("launcher pid=%d\n", (int)getpid());
	fflush(stdout);
	if (strcmp(argv[1], "spawn") == 0) {
		pid_t child;
		int error = posix_spawn(&child, argv[3], NULL, NULL, argv + 3, environ);
		if (error) {
			printf("spawn errno=%d\n", error);
			return 1;
		}
		int status = 0;
		waitpid(child, &status, 0);
		printf("spawned exit=%d same-pid=%d\n", WEXITSTATUS(status), child == getpid());
		/* The launcher itself never joined: its own image is still ordinary. */
		struct memgroup_stat own = { .fd = MEMGROUP_NO_FD };
		printf("launcher own-group=%d\n", __kandelo_memgroup_v1(&own, sizeof own, MEMGROUP_OP_STAT));
		return 0;
	}
	execv(argv[3], argv + 3);
	printf("exec errno=%d\n", errno);
	/* A refused exec leaves this image running with its exec group intact. */
	FILE *self = fopen("/proc/self/memgroup", "r");
	char line[96];
	while (self && fgets(line, sizeof line, self)) {
		if (strncmp(line, "exec:", 5) == 0) printf("still-selected %d\n", strstr(line, "none") == NULL);
	}
	return 3;
}
