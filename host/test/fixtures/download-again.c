/* Use a file and a program whose downloads fail at first. Says how each use
 * ends, and waits for a line of input before the second round. */
#include <errno.h>
#include <fcntl.h>
#include <spawn.h>
#include <stdio.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

extern char **environ;

static void use(const char *what, int fd)
{
	char bytes[5] = "";
	ssize_t count = pread(fd, bytes, 4, 0);
	printf("%s: %s\n", what, count == 4 ? bytes : strerror(errno));
}

static void start(void)
{
	char *args[] = { "late", NULL };
	pid_t child;
	int error = posix_spawn(&child, "/bin/late", NULL, NULL, args, environ), status = -1;

	if (error == 0) waitpid(child, &status, 0);
	printf("start: %s %d\n", strerror(error), status);
}

int main(void)
{
	int first = open("/data", O_RDONLY), second;
	char line[2];

	use("first", first);
	use("first", first);
	start();
	fflush(stdout);
	if (!fgets(line, sizeof line, stdin)) return 1;
	use("first", first);
	second = open("/data", O_RDONLY);
	use("second", second);
	use("first", first);
	start();
	return 0;
}
