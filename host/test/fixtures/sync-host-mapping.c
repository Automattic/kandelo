// Changes the file at argv[2] through a shared mapping, synchronizes it as
// argv[1] says, and then keeps it mapped until the computer stops.
#define _GNU_SOURCE
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/mman.h>
#include <unistd.h>

int main(int argc, char **argv) {
    int fd = argc > 2 ? open(argv[2], O_RDWR) : -1;
    char *file = mmap(NULL, 5, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    if (fd < 0 || file == MAP_FAILED) { perror("map"); return 1; }
    memcpy(file, "after", 5);
    int result = strcmp(argv[1], "fsync") == 0 ? fsync(fd)
        : strcmp(argv[1], "range") == 0 ? sync_file_range(fd, 0, 5, SYNC_FILE_RANGE_WRITE)
        : 0;
    if (result != 0) { perror(argv[1]); return 1; }
    puts("done");
    fflush(stdout);
    for (;;) pause();
}
