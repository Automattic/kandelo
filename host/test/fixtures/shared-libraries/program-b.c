/* A second program, linked against the same libraries. */
#include "top.h"
#include <stdio.h>

int program_value = 1;
int program_hook(int value) { return -value; }
int program_early(void) { return 0; }

int main(int argc, char **argv)
{
    printf("program-b %s: counter=%d calls=%d hook=%d compute=%d events=%s\n",
           argc > 1 ? argv[1] : "", base_counter, top_calls, base_use_program(5),
           top_compute(2), base_events());
    base_counter = 1234;
    return argc > 1 ? 3 : 0;
}
