#include <errno.h>
#include <unistd.h>

int main(void)
{
    int object = 0;
    /* A guessed request number is insufficient without the extension import. */
    long result = syscall(PSYNC_TEST_REQUEST, 1, &object, 1, 0, 0, 0);
    return result == -1 && errno == ENOSYS ? 0 : 1;
}
