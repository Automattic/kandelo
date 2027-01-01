/*
 * pointer-devices COUNT -- what the computer's pointer sends to its two devices.
 *
 * Prints READY, then every key, wheel and position event of /dev/input/event1
 * and every packet of /dev/input/mice as they come, until COUNT button releases
 * have come from both.
 */
#include <fcntl.h>
#include <linux/input.h>
#include <poll.h>
#include <stdio.h>
#include <stdlib.h>
#include <unistd.h>

int main(int argc, char **argv)
{
    int count = argc > 1 ? atoi(argv[1]) : 1, released[2] = { 0, 0 }, held = 0;
    struct pollfd fds[2] = {
        { .fd = open("/dev/input/event1", O_RDONLY | O_NONBLOCK), .events = POLLIN },
        { .fd = open("/dev/input/mice", O_RDONLY | O_NONBLOCK), .events = POLLIN },
    };
    if (fds[0].fd < 0 || fds[1].fd < 0)
        return 1;
    printf("READY\n");
    fflush(stdout);
    while (released[0] < count || released[1] < count) {
        struct input_event event;
        signed char packet[3];
        if (poll(fds, 2, -1) < 0)
            return 2;
        while (read(fds[0].fd, &event, sizeof event) == sizeof event) {
            static const char *const names[] = { 0, "key", "wheel", "at" };
            if (event.type == EV_SYN || event.type > EV_ABS)
                continue;
            printf("%s %d %d\n", names[event.type], event.code, event.value);
            released[0] += event.type == EV_KEY && event.value == 0;
        }
        while (read(fds[1].fd, packet, 3) == 3) {
            printf("mouse %d %d %d\n", packet[1], packet[2], packet[0] & 7);
            released[1] += held && !(packet[0] & 7);
            held = packet[0] & 7;
        }
        fflush(stdout);
    }
    return 0;
}
