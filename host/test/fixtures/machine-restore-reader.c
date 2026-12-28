/*
 * Reads a new file of the root image every five milliseconds and prints
 * its text: /foo/0, /foo/1, and so on until one is missing.
 * host/test/machine-restore.test.ts freezes the machine under it, runs the
 * copy in a new host, and checks that the files not read before come out
 * of the image the new host supplies.
 */
#include <fcntl.h>
#include <stdio.h>
#include <time.h>
#include <unistd.h>

int main(void)
{
    setvbuf(stdout, NULL, _IOLBF, 0);
    for (unsigned count = 0;; count++) {
        struct timespec nap = { .tv_sec = 0, .tv_nsec = 5000000 };
        char path[32], text[32];
        snprintf(path, sizeof path, "/foo/%u", count);
        int fd = open(path, O_RDONLY);
        if (fd < 0) return 0;
        ssize_t length = read(fd, text, sizeof text - 1);
        if (length < 0) return 1;
        text[length] = '\0';
        close(fd);
        printf("%s\n", text);
        nanosleep(&nap, NULL);
    }
}
