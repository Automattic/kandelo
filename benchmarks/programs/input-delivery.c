/* input-delivery.c — Read pointer moves from /dev/input/event1.
 *
 * argv: input-delivery <moves_per_wave> <waves>
 *
 * Prints "ready" once the device is open. The host then sends one wave of
 * moves, and sends the next only after this program prints "wave N", so the
 * device's queue never overflows. The host times the waves; a dropped event
 * (SYN_DROPPED) fails the run, because the count would then be wrong. */
#include <fcntl.h>
#include <linux/input.h>
#include <stdio.h>
#include <stdlib.h>
#include <unistd.h>

int main(int argc, char **argv) {
    if (argc != 3) {
        fprintf(stderr, "usage: input-delivery <moves_per_wave> <waves>\n");
        return 2;
    }
    long per_wave = atol(argv[1]);
    long waves = atol(argv[2]);

    int fd = open("/dev/input/event1", O_RDONLY);
    if (fd < 0) {
        perror("open /dev/input/event1");
        return 1;
    }
    printf("ready\n");
    fflush(stdout);

    /* As many events at once as libinput reads. */
    struct input_event events[64];
    for (long wave = 0; wave < waves; wave++) {
        long moves = 0;
        while (moves < per_wave) {
            ssize_t n = read(fd, events, sizeof events);
            if (n <= 0) {
                perror("read /dev/input/event1");
                return 1;
            }
            for (size_t i = 0; i < (size_t)n / sizeof events[0]; i++) {
                if (events[i].type != EV_SYN) continue;
                if (events[i].code == SYN_DROPPED) {
                    fprintf(stderr, "the device dropped events\n");
                    return 1;
                }
                moves++;
            }
        }
        printf("wave %ld\n", wave);
        fflush(stdout);
    }
    return 0;
}
