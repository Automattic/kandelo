/* spawn-groups: prints the user, the group and the supplementary groups that
 * it was started with, and those of a program that it starts itself. */
#include <spawn.h>
#include <stdio.h>
#include <sys/wait.h>
#include <unistd.h>

extern char **environ;

int main(int argc, char **argv)
{
    gid_t groups[64];
    int count = getgroups(64, groups);

    if (count < 0)
        return 1;
    printf("%s %u:%u", argc > 1 ? "child" : "first", (unsigned)getuid(), (unsigned)getgid());
    for (int i = 0; i < count; i++)
        printf(" %u", (unsigned)groups[i]);
    printf("\n");
    fflush(stdout);
    if (argc > 1)
        return 0;

    pid_t child;
    int status;
    char *arguments[] = { argv[0], "child", NULL };
    if (posix_spawn(&child, "/bin/spawn-groups", NULL, NULL, arguments, environ) || waitpid(child, &status, 0) != child)
        return 1;
    return status;
}
