/*
 * Prints "ready", then reads one line of its standard input and forks two
 * children. Each child writes its own letter to one pipe, one byte for each
 * write(), with no lock between the children. The program then prints the
 * bytes of the pipe: the order in which the kernel served the writes.
 * Returns 1 when a call fails. host/test/machine-replication.test.ts
 * freezes a recording machine after "ready", lets it run on, and runs the
 * copy in a new host with the recorded replication log: the copy must print
 * the order of the recording machine, not the order in which its own host
 * runs the two children.
 *
 * The writers are processes, not threads: two threads also race in their
 * shared memory, where no kernel orders them.
 */
#include <stdio.h>
#include <sys/wait.h>
#include <unistd.h>

#define WRITES 2000

static int ends[2];
static int start[2];

static pid_t writer(char letter)
{
    char go;
    pid_t child = fork();

    if (child != 0) return child;
    if (read(start[0], &go, 1) != 1) _exit(1);
    for (int index = 0; index < WRITES; index++) {
        if (write(ends[1], &letter, 1) != 1) _exit(1);
    }
    _exit(0);
}

int main(void)
{
    char line[64];
    char order[2 * WRITES + 1] = { 0 };
    int status;

    setvbuf(stdout, NULL, _IOLBF, 0);
    if (pipe(ends) != 0 || pipe(start) != 0) return 1;
    printf("ready\n");
    if (read(0, line, sizeof line) <= 0) return 1;
    if (writer('a') < 0 || writer('b') < 0) return 1;
    if (write(start[1], "go", 2) != 2) return 1;
    for (int child = 0; child < 2; child++) {
        if (wait(&status) < 0 || !WIFEXITED(status) || WEXITSTATUS(status) != 0) return 1;
    }
    if (read(ends[0], order, 2 * WRITES) != 2 * WRITES) return 1;
    printf("%s\n", order);
    return 0;
}
