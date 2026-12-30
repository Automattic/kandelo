/* A program's environment is its own memory, and only exec passes it on. */
#include <errno.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

extern char **environ;

enum { MANY = 200000 };

static int is(const char *name, const char *expected)
{
	const char *value = getenv(name);
	return expected ? value && !strcmp(value, expected) : !value;
}

#define CHECK(what) do { if (!(what)) return printf("line %d: %s\n", __LINE__, #what), 1; } while (0)

int main(int argc, char **argv)
{
	if (argc > 1) {
		CHECK(argc == MANY + 1 && !strcmp(argv[MANY], "a-file") && !argv[argc]);
		CHECK(is("SET", "child") && is("PUT", "in place") && is("HOME", NULL));
		CHECK(getenv("LONG") && strlen(getenv("LONG")) == 1000000);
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
	CHECK(!setenv("LONG", value, 1) && is("LONG", value));
	CHECK(!setenv("SET", "child", 1));

	/* Exec limits only all of it together (ARG_MAX): not one string, and not
	 * how many there are, as for `rm *` in a large directory. */
	char **many = calloc(MANY + 2, sizeof *many);
	CHECK(many);
	for (int i = 1; i <= MANY; i++) many[i] = "a-file";
	many[0] = "environment";
	execv("/bin/environment", many);
	perror("execv");
	return 1;
}
