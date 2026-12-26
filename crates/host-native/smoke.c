#include <errno.h>
#include <fcntl.h>
#include <kandelo/clipboard.h>
#include <linux/input.h>
#include <setjmp.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>

/* Prints the text the host's user pastes. */
static int clipboard_guest(void)
{
    const struct timespec delay = { .tv_nsec = 1000000 };
    struct { struct kandelo_clipboard_record header; char text[64]; } record;
    struct kandelo_clipboard_ack ack = { 0 };
    ssize_t length;
    int fd = open(KANDELO_CLIPBOARD_DEVICE_PATH, O_RDWR | O_NONBLOCK);
    if (fd < 0)
        return 1;
    while ((length = read(fd, &record, sizeof record)) < 0)
        if (errno != EAGAIN || nanosleep(&delay, 0) != 0)
            return 2;
    ack.seq = record.header.seq;
    if (write(STDOUT_FILENO, record.text, record.header.len) != (ssize_t)record.header.len ||
        write(fd, &ack, sizeof ack) != sizeof ack)
        return 3;
    return 0;
}

/* Prints each event of an evdev device until a key or button is released. */
static int input_guest(const char *device)
{
    const struct timespec delay = { .tv_nsec = 1000000 };
    struct input_event event;
    int fd = open(device, O_RDONLY | O_NONBLOCK);
    if (fd < 0)
        return 1;
    for (;;) {
        ssize_t length = read(fd, &event, sizeof event);
        if (length < 0 && (errno != EAGAIN || nanosleep(&delay, 0) != 0))
            return 2;
        if (length != sizeof event || event.type == EV_SYN)
            continue;
        dprintf(STDOUT_FILENO, "%d:%d:%d ", event.type, event.code, event.value);
        if (event.type == EV_KEY && event.value == 0)
            return 0;
    }
}

/* Plays 200 ms of sound and checks that it took that long. */
static int sound_guest(void)
{
    const struct timespec delay = { .tv_nsec = 1000000 };
    static const char sound[48000 / 5 * 4];
    struct timespec start, end;
    size_t written = 0;
    int fd = open("/dev/dsp", O_WRONLY | O_NONBLOCK);
    if (fd < 0 || clock_gettime(CLOCK_MONOTONIC, &start) != 0)
        return 1;
    while (written < sizeof sound) {
        ssize_t length = write(fd, sound + written, sizeof sound - written);
        if (length < 0 && (errno != EAGAIN || nanosleep(&delay, 0) != 0))
            return 2;
        if (length > 0)
            written += length;
    }
    /* A close waits for the sound to end. This host leaves the waiting to us. */
    while (close(fd) != 0)
        if (errno != EAGAIN || nanosleep(&delay, 0) != 0)
            return 3;
    if (clock_gettime(CLOCK_MONOTONIC, &end) != 0)
        return 4;
    long elapsed = (end.tv_sec - start.tv_sec) * 1000 + (end.tv_nsec - start.tv_nsec) / 1000000;
    if (elapsed < 195 || elapsed > 2000) {
        dprintf(STDERR_FILENO, "200 ms of sound took %ld ms\n", elapsed);
        return 5;
    }
    return 0;
}

int main(int argc, char **argv)
{
    if (argc == 2 && !strcmp(argv[0], "input-guest"))
        return input_guest(argv[1]);
    if (argc == 1 && !strcmp(argv[0], "sound-guest"))
        return sound_guest();
    if (argc == 1 && !strcmp(argv[0], "clipboard-guest"))
        return clipboard_guest();
    if (argc == 1 && !strcmp(argv[0], "terminate-guest")) {
        raise(SIGTERM);
        return 8;
    }
    if (argc == 2 && !strcmp(argv[0], "build-guest")) {
        const char *environment = getenv("KANDELO_BUILD_TEST");
        if (strcmp(argv[1], "arg with spaces") || !environment || strcmp(environment, "guest environment"))
            return 4;
        jmp_buf jump;
        int jumped = setjmp(jump);
        if (jumped == 0)
            longjmp(jump, 13);
        if (jumped != 13)
            return 6;
        if (write(STDOUT_FILENO, argv[1], strlen(argv[1])) != (ssize_t)strlen(argv[1]) ||
            write(STDERR_FILENO, environment, strlen(environment)) != (ssize_t)strlen(environment))
            return 5;
        return 7;
    }
    char buffer[8];
    int fd = open("/probe", O_RDONLY);
    if (fd < 0)
        return 1;
    struct stat metadata;
    /* The runner's image packs /probe into one 4 KiB direct block. */
    if (fstat(fd, &metadata) != 0 || metadata.st_blksize <= 0 ||
        metadata.st_blocks != 4096 / 512)
        return 9;
    if (read(fd, buffer, sizeof buffer) != sizeof buffer ||
        memcmp(buffer, "kandelo\n", sizeof buffer) != 0 || close(fd) != 0)
        return 2;

    const struct timespec delay = { .tv_nsec = 10000000 };
    if (nanosleep(&delay, 0) != 0)
        return 3;
    struct timespec thread_time, process_time;
    if (clock_gettime(CLOCK_THREAD_CPUTIME_ID, &thread_time) != 0 ||
        clock_gettime(CLOCK_PROCESS_CPUTIME_ID, &process_time) != 0)
        return 9;
    if (process_time.tv_sec < thread_time.tv_sec ||
        (process_time.tv_sec == thread_time.tv_sec && process_time.tv_nsec < thread_time.tv_nsec))
        return 10;
    return 0;
}
