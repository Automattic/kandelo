/*
 * keyboard-console MODE COUNT -- what a key sends to the terminal of the
 * program that owns /dev/fb0, in one KDSKBMODE mode.
 *
 * Prints READY, then COUNT bytes of the terminal's input in hexadecimal, then
 * the evdev key events that came with them (code and value).
 */
#include <errno.h>
#include <fcntl.h>
#include <linux/input.h>
#include <linux/kd.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/ioctl.h>
#include <termios.h>
#include <unistd.h>

#define CHECK(cond)                                                         \
    do {                                                                    \
        if (!(cond)) {                                                      \
            printf("FAIL %s:%d: %s (errno=%d)\n", __FILE__, __LINE__, #cond, errno); \
            return 1;                                                       \
        }                                                                   \
    } while (0)

int main(int argc, char **argv)
{
    int mode, initial, count;
    struct termios saved, raw;
    struct input_event event;

    if (argc != 3)
        return 2;
    mode = atoi(argv[1]);
    count = atoi(argv[2]);
    CHECK(open("/dev/fb0", O_RDWR) >= 0);
    int keyboard = open("/dev/input/event0", O_RDONLY | O_NONBLOCK);
    CHECK(keyboard >= 0);
    CHECK(tcgetattr(0, &saved) == 0);
    raw = saved;
    cfmakeraw(&raw);
    raw.c_oflag = saved.c_oflag;
    CHECK(tcsetattr(0, TCSANOW, &raw) == 0);
    CHECK(ioctl(0, KDGKBMODE, &initial) == 0 && initial == K_UNICODE);
    CHECK(ioctl(0, KDSKBMODE, 9) < 0 && errno == EINVAL);
    CHECK(ioctl(0, KDSKBMODE, mode) == 0);
    printf("READY\n");
    fflush(stdout);
    printf("tty");
    while (count-- > 0) {
        unsigned char byte;
        CHECK(read(0, &byte, 1) == 1);
        printf(" %02x", byte);
    }
    printf("\nkeys");
    while (read(keyboard, &event, sizeof event) == sizeof event)
        if (event.type == EV_KEY)
            printf(" %d:%d", event.code, event.value);
    printf("\n");
    CHECK(ioctl(0, KDSKBMODE, initial) == 0);
    CHECK(tcsetattr(0, TCSANOW, &saved) == 0);
    return 0;
}
