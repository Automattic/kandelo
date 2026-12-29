/*
 * Opens the directory argv[1], and in it "foo" to read and "bar" to write.
 * Moves three bytes from the first file to the second, sleeps one second,
 * moves three more bytes and prints them. host/test/machine-restore.test.ts
 * freezes the machine during the sleep and runs the copy in a new host,
 * which must open the directory and both files again, each file at the
 * offset the program had reached.
 */
#include <fcntl.h>
#include <stdio.h>
#include <sys/stat.h>
#include <unistd.h>

int main(int argc, char **argv)
{
    char bytes[4] = { 0 };
    struct stat status;
    int directory;
    int in;
    int out;

    setvbuf(stdout, NULL, _IOLBF, 0);
    if (argc < 2) return 1;
    directory = open(argv[1], O_RDONLY | O_DIRECTORY);
    in = openat(directory, "foo", O_RDONLY);
    out = openat(directory, "bar", O_WRONLY | O_CREAT | O_TRUNC, 0644);
    if (directory < 0 || in < 0 || out < 0) return 2;
    if (read(in, bytes, 3) != 3 || write(out, bytes, 3) != 3) return 3;
    printf("opened\n");
    sleep(1);
    if (read(in, bytes, 3) != 3) return 4;
    if (write(out, bytes, 3) != 3) return 5;
    if (fstat(directory, &status) != 0 || !S_ISDIR(status.st_mode)) return 6;
    if (openat(directory, "foo", O_RDONLY) < 0) return 7;
    printf("%s\n", bytes);
    return 0;
}
