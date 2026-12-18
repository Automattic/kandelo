/*
 * Guest side of host/test/memgroup-launch.test.ts: report which memory group
 * this process and a forked child run in. Built ordinary and translated to a
 * grouped build by the test.
 */
#include <errno.h>
#include <spawn.h>
#include <stdio.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

#include <kandelo/memgroup.h>

#ifdef NO_GROUPED_BUILD
/* Different bytes from the grouped-build twin, so the test image carries no
 * grouped build for this program. */
__attribute__((used)) const char memgroup_member_variant[] = "no grouped build";
#endif

extern char **environ;

static void report(const char *who)
{
	struct memgroup_stat stat = { .fd = MEMGROUP_NO_FD };
	int r = __kandelo_memgroup_v1(&stat, sizeof stat, MEMGROUP_OP_STAT);
	if (r < 0) {
		printf("%s group none (%d)\n", who, r);
		return;
	}
	printf("%s group name=%s bytes=%llu processes=%u gpu=%u cow=%u allocated=%d\n", who, stat.name,
	       (unsigned long long)stat.memory_bytes, stat.processes, stat.flags & MEMGROUP_GPU,
	       !!(stat.flags & MEMGROUP_COPY_ON_WRITE), stat.allocated_bytes > 0);
}

int main(int argc, char **argv)
{
	char line[128];
	FILE *self = fopen("/proc/self/memgroup", "r");
	if (self && fgets(line, sizeof line, self)) {
		/* "image:\t<id> <name>" or "image:\tnone"; the id varies. */
		char *name = strrchr(line, ' ');
		printf("proc image=%s", strstr(line, "none") ? "none\n" : (name ? name + 1 : line));
	}
	if (self) fclose(self);
	printf("member pid=%d\n", (int)getpid());
	report("parent");
	if (argc > 2 && strcmp(argv[1], "cat") == 0) {
		/* Print a file, for the test to read the kernel's procfs views. */
		FILE *file = fopen(argv[2], "r");
		if (!file) {
			printf("cat %s: failed\n", argv[2]);
			return 1;
		}
		while (fgets(line, sizeof line, file)) fputs(line, stdout);
		fclose(file);
		return 0;
	}
	if (argc > 2 && strcmp(argv[1], "spawn") == 0) {
		/* Start another program from this one and report how it ended. */
		pid_t child;
		fflush(stdout);
		int error = posix_spawn(&child, argv[2], NULL, NULL, argv + 2, environ);
		if (error) {
			printf("spawn errno=%d\n", error);
			return 4;
		}
		int status = 0;
		waitpid(child, &status, 0);
		printf("spawned exit %d\n", WEXITSTATUS(status));
		report("after-spawn");
		return 0;
	}
	if (argc > 2 && strcmp(argv[1], "exec") == 0) {
		fflush(stdout);
		execv(argv[2], argv + 2);
		printf("exec errno=%d\n", errno);
		report("after-refused-exec");
		return 4;
	}
	if (argc > 1 && strcmp(argv[1], "hold") == 0) {
		/* Stay a member until the test writes a byte to stdin. */
		char byte;
		printf("holding\n");
		fflush(stdout);
		(void)!read(0, &byte, 1);
		return 0;
	}
	if (argc > 1 && strcmp(argv[1], "fork") == 0) {
		fflush(stdout);
		pid_t child = fork();
		if (child == 0) {
			report("child");
			return 0;
		}
		int status = 0;
		waitpid(child, &status, 0);
		printf("child exit %d\n", WEXITSTATUS(status));
	}
	return 0;
}
