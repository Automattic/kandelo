/* For host/test/unheard-terminal.test.ts and its half in browsers.
 *
 * write: 30,000 numbered lines to its terminal. The first time that this has
 *        no room, it says so in a FIFO.
 * watch: says in its terminal what comes from the FIFO. */
#include <fcntl.h>
#include <poll.h>
#include <stdio.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

int main(int argc, char **argv) {
    char lines[1101], byte = 'f';
    int told = 0;
    mkfifo("/tmp/full", 0600);
    int full = open("/tmp/full", O_RDWR);
    if (argc != 2 || full < 0) return 2;
    if (strcmp(argv[1], "watch") == 0) {
        while (read(full, &byte, 1) == 1) if (write(1, "full\n", 5) != 5) return 3;
        return 4;
    }
    for (int line = 0; line < 30000;) {
        struct pollfd terminal = { .fd = 1, .events = POLLOUT };
        int length = 0;
        for (int i = 0; i < 100; i++) length += sprintf(lines + length, "line %05d\n", line++);
        if (!told && poll(&terminal, 1, 0) == 0) told = write(full, &byte, 1) == 1;
        if (write(1, lines, length) != length) return 5;
    }
    return 0;
}
