/* Forks with libone and libdata loaded, in that order. libone imports from the
 * program and libdata from nothing. */
#include <stdio.h>
#include <sys/wait.h>
#include <unistd.h>

int one_value(void);
extern const int data_values[];

int main(void)
{
    int status = -1;
    pid_t child = fork();
    if (child == 0) _exit(one_value() + data_values[2]);
    waitpid(child, &status, 0);
    printf("child=%d\n", WIFEXITED(status) ? WEXITSTATUS(status) : -status);
    return 0;
}
