/* A program may have both clone() and fork(). Kandelo makes no process with
 * clone(), which says so; fork() works after that. */
#define _GNU_SOURCE
#include <errno.h>
#include <sched.h>
#include <signal.h>
#include <stdio.h>
#include <sys/wait.h>
#include <unistd.h>

static char stack[65536];
static int child(void *arg) { return *(int *)arg; }

int main(void)
{
	int seven = 7, status;
	int pid = clone(child, stack + sizeof stack, SIGCHLD, &seven);
	if (pid != -1 || errno != ENOSYS) { printf("clone: %d, errno %d\n", pid, errno); return 1; }
	pid = fork();
	if (pid == 0) _exit(seven);
	if (pid < 0 || waitpid(pid, &status, 0) != pid || !WIFEXITED(status) || WEXITSTATUS(status) != 7) { printf("fork: %d\n", pid); return 2; }
	puts("PASS");
	return 0;
}
