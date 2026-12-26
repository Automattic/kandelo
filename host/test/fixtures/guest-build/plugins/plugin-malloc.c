/* A plugin module that needs nothing from its host program but libc
 * functions the program links itself. */
#include <stdio.h>
#include <stdlib.h>

int plugin_run(int x) {
    int *copy = malloc(sizeof *copy);
    if (!copy) return -1;
    *copy = x;
    /* A plain string would compile to puts, which the program does not link. */
    printf("plugin: malloc %d\n", x);
    x += *copy;
    free(copy);
    return x;
}
