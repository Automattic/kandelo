/* Stays in the memory group that it was started in, so that the group lives on
 * between a test's programs. */
#include <unistd.h>

int main(void)
{
    for (;;) pause();
}
