/* Stands for a linker and for the guest's rustc: says how it was run. */
#include <stdio.h>
#include <stdlib.h>

int main(int argc, char **argv)
{
    for (int i = 0; i < argc; i++) printf("<%s>", argv[i]);
    printf(" ADDED=%s REMOVED=%s\n", getenv("ADDED"), getenv("REMOVED"));
    fputs("a warning\n", stderr);
    return 3;
}
