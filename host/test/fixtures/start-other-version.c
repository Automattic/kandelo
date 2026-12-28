/* Try to start argv[1] in the two ways a shell can, and say what each gives. */
#include <errno.h>
#include <spawn.h>
#include <stdio.h>
#include <unistd.h>

extern char **environ;

int main(int argc, char **argv)
{
	char *args[] = { argv[1], NULL };
	pid_t child;

	if (argc != 2) return 2;
	printf("spawn %d\n", posix_spawn(&child, argv[1], NULL, NULL, args, environ) == ENOEXEC);
	fflush(stdout);
	execv(argv[1], args);
	printf("exec %d\n", errno == ENOEXEC);
	return 0;
}
