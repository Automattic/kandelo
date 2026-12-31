/* Holds the file argv[1] open. WHY C: a program's own open of a host file. */
#include <fcntl.h>
#include <stdio.h>
#include <unistd.h>

int main(int argc, char **argv)
{
    if (argc != 2 || open(argv[1], O_RDONLY) < 0)
        return 1;
    puts("open");
    fflush(stdout);
    for (;;)
        pause();
}
