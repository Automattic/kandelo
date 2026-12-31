/* Greets the name in the file argv[1], in the file argv[2]. A child process
 * says the first word, so that a computer needs all that a fork needs. */
#include <stdio.h>
#include <sys/wait.h>
#include <unistd.h>

int main(int argc, char **argv)
{
    char name[64], word[64] = "";
    int ends[2], status;
    FILE *file = argc == 3 ? fopen(argv[1], "r") : NULL;

    if (!file || !fgets(name, sizeof name, file) || fclose(file) || pipe(ends))
        return 2;
    pid_t child = fork();
    if (child == 0)
        _exit(write(ends[1], "hello", 5) == 5 ? 0 : 3);
    if (child < 0 || waitpid(child, &status, 0) != child || status != 0)
        return 4;
    if (read(ends[0], word, sizeof word - 1) != 5)
        return 5;
    file = fopen(argv[2], "w");
    if (!file || fprintf(file, "%s %s", word, name) < 0 || fclose(file))
        return 6;
    puts("greeted");
    return 0;
}
