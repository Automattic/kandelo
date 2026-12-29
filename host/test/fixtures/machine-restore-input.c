/*
 * Prints "ready", then reads one line of its standard input and prints it
 * after "got ". With the argument "count" it sleeps one second instead,
 * reads its standard input to the end and prints how many bytes it read.
 * With the argument "fork" a child that it forks after the read prints the
 * line after "child got ".
 * host/test/machine-restore.test.ts freezes the machine after "ready" and
 * runs the copy in a new host, which must deliver the input the host
 * writes: to a PTY, to the host pipe on descriptor 0, and the bytes that
 * the pipe had not yet accepted in the frozen host. A restored process must
 * also be able to fork.
 */
#include <stdio.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

int main(int argc, char **argv)
{
    char line[64];
    ssize_t length;

    setvbuf(stdout, NULL, _IOLBF, 0);
    printf("ready\n");
    if (argc > 1 && strcmp(argv[1], "count") == 0) {
        char bytes[4096];
        long total = 0;
        ssize_t count;

        sleep(1);
        while ((count = read(0, bytes, sizeof bytes)) > 0) total += count;
        if (count < 0) return 1;
        printf("read %ld\n", total);
        return 0;
    }
    length = read(0, line, sizeof line - 1);
    if (length <= 0) return 1;
    line[length] = 0;
    if (argc > 1 && strcmp(argv[1], "fork") == 0) {
        int status;
        pid_t child = fork();

        if (child < 0) return 1;
        if (child == 0) {
            printf("child got %s", line);
            return 0;
        }
        if (waitpid(child, &status, 0) != child) return 1;
        return WIFEXITED(status) ? WEXITSTATUS(status) : 1;
    }
    printf("got %s", line);
    return 0;
}
