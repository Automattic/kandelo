/* A program's environment is its own memory, and only exec passes it on. */
#include <errno.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

extern char **environ;

static int is(const char *name, const char *expected)
{
	const char *value = getenv(name);
	return expected ? value && !strcmp(value, expected) : !value;
}

#define CHECK(what) do { if (!(what)) return printf("line %d: %s\n", __LINE__, #what), 1; } while (0)

int main(int argc, char **argv)
{
	if (argc > 1) {
		CHECK(is("SET", "child") && is("PUT", "in place") && is("HOME", NULL));
		puts("ENVIRONMENT_PASS");
		return 0;
	}
	CHECK(is("HOME", "/home/test") && is("PATH", "/usr/bin"));

	CHECK(!setenv("SET", "one", 1) && is("SET", "one"));
	CHECK(!setenv("SET", "two", 0) && is("SET", "one"));
	CHECK(!setenv("SET", "", 1) && is("SET", ""));
	CHECK(setenv("", "x", 1) == -1 && errno == EINVAL);
	CHECK(setenv("A=B", "x", 1) == -1 && errno == EINVAL);
	CHECK(!unsetenv("HOME") && is("HOME", NULL) && !unsetenv("HOME"));

	/* The string itself becomes part of the environment. */
	static char put[] = "PUT=out there";
	CHECK(!putenv(put) && getenv("PUT") == put + 4);
	strcpy(put + 4, "in place");
	CHECK(is("PUT", "in place"));

	/* No system limits what a program keeps in its own memory. */
	enum { LONG = 1000000 };
	char *value = malloc(LONG + 1);
	CHECK(value);
	memset(value, 'x', LONG);
	value[LONG] = 0;
	CHECK(!setenv("LONG", value, 1) && is("LONG", value) && !unsetenv("LONG"));
	free(value);

	CHECK(!setenv("SET", "child", 1));
	execv("/bin/environment", (char *[]){ "environment", "again", NULL });
	perror("execv");
	return 1;
}
