/*
 * The first open of /dev/dri/card0 becomes DRM master, which the host's
 * display must learn, so the kernel Worker serves it; a later open does not
 * and may run in this thread. Both must succeed.
 */
#include <fcntl.h>
#include <stdio.h>

int main(void)
{
    int master = open("/dev/dri/card0", O_RDWR | O_CLOEXEC);
    int second = open("/dev/dri/card0", O_RDWR | O_CLOEXEC);
    printf("%s\n", master >= 0 && second >= 0 ? "ok" : "failed");
    return master < 0 || second < 0;
}
