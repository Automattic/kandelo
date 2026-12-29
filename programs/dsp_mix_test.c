/*
 * dsp_mix_test — several simultaneous /dev/dsp writers.
 *
 * Used by host/node/test/audio-mix.test.ts to verify OSS virtual channels: each
 * open of /dev/dsp is its own stream, the kernel mixes them, and each stream
 * keeps its own delay, drain and underrun behavior.
 *
 *   dsp_mix_test tone VALUE FRAMES [RATE CHANNELS FORMAT PAUSE_AT PAUSE_MS]
 *       Open /dev/dsp, configure it, write FRAMES frames whose every sample
 *       is VALUE (S16) or VALUE as an unsigned byte (U8) with blocking
 *       writes, optionally stop writing for PAUSE_MS after PAUSE_AT frames,
 *       then SNDCTL_DSP_SYNC and close. Prints one line:
 *       DSP_MIX_RESULT {"value":..,"frames":..,"max_delay":..,...}
 *
 *   dsp_mix_test multi SPEC...
 *       Fork one child per SPEC and wait for all of them. A SPEC is a
 *       space-separated argument list: "tone ..." runs the tone mode above
 *       in the child; a SPEC starting with "/" is exec'd. Exits nonzero if
 *       any child fails.
 */
#include <errno.h>
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/soundcard.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static double now_ms(void) {
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return ts.tv_sec * 1000.0 + ts.tv_nsec / 1e6;
}

static int set(int fd, unsigned long request, int value, const char *name) {
    int arg = value;
    if (ioctl(fd, request, &arg) < 0) {
        fprintf(stderr, "ioctl %s: %s\n", name, strerror(errno));
        exit(1);
    }
    return arg;
}

static int tone(int argc, char **argv) {
    if (argc < 2) {
        fprintf(stderr, "usage: tone VALUE FRAMES [RATE CHANNELS FORMAT PAUSE_AT PAUSE_MS]\n");
        return 2;
    }
    int value = atoi(argv[0]);
    long frames = atol(argv[1]);
    int rate = argc > 2 ? atoi(argv[2]) : 48000;
    int channels = argc > 3 ? atoi(argv[3]) : 2;
    int u8 = argc > 4 && strcmp(argv[4], "u8") == 0;
    long pause_at = argc > 5 ? atol(argv[5]) : -1;
    int pause_ms = argc > 6 ? atoi(argv[6]) : 0;

    int fd = open("/dev/dsp", O_WRONLY);
    if (fd < 0) {
        perror("open /dev/dsp");
        return 1;
    }
    set(fd, SNDCTL_DSP_SETFMT, u8 ? AFMT_U8 : AFMT_S16_LE, "SETFMT");
    set(fd, SNDCTL_DSP_CHANNELS, channels, "CHANNELS");
    int actual_rate = set(fd, SNDCTL_DSP_SPEED, rate, "SPEED");
    /* SDL2's request: two fragments of 512 frames. */
    int frame_bytes = (u8 ? 1 : 2) * channels;
    int frag_exp = 0;
    while ((1 << (frag_exp + 1)) <= 512 * frame_bytes) frag_exp++;
    set(fd, SNDCTL_DSP_SETFRAGMENT, (2 << 16) | frag_exp, "SETFRAGMENT");
    audio_buf_info space;
    if (ioctl(fd, SNDCTL_DSP_GETOSPACE, &space) < 0) {
        perror("GETOSPACE");
        return 1;
    }
    int capacity = space.fragstotal * space.fragsize;

    unsigned char chunk[1024];
    int chunk_frames = (int)sizeof(chunk) / frame_bytes;
    for (int i = 0; i < chunk_frames * channels; i++) {
        if (u8) {
            chunk[i] = (unsigned char)value;
        } else {
            int16_t s = (int16_t)value;
            memcpy(chunk + i * 2, &s, 2);
        }
    }

    double start = now_ms();
    long written = 0;
    int max_delay = 0, min_delay_running = capacity, over_capacity = 0;
    while (written < frames) {
        if (pause_at >= 0 && written >= pause_at && pause_ms > 0) {
            usleep(pause_ms * 1000);
            pause_ms = 0;
        }
        long n = frames - written;
        if (n > chunk_frames) n = chunk_frames;
        if (pause_at >= 0 && pause_ms > 0 && written < pause_at && written + n > pause_at)
            n = pause_at - written;
        ssize_t r = write(fd, chunk, (size_t)(n * frame_bytes));
        if (r < 0) {
            perror("write");
            return 1;
        }
        written += r / frame_bytes;
        int delay = 0;
        if (ioctl(fd, SNDCTL_DSP_GETODELAY, &delay) < 0) {
            perror("GETODELAY");
            return 1;
        }
        if (delay > max_delay) max_delay = delay;
        if (delay > capacity) over_capacity = 1;
        if (written > frames / 4 && written < frames * 3 / 4 && delay < min_delay_running)
            min_delay_running = delay;
    }
    if (ioctl(fd, SNDCTL_DSP_SYNC, 0) < 0) {
        perror("SYNC");
        return 1;
    }
    double synced = now_ms();
    int after_sync = -1;
    ioctl(fd, SNDCTL_DSP_GETODELAY, &after_sync);
    count_info ptr;
    if (ioctl(fd, SNDCTL_DSP_GETOPTR, &ptr) < 0) {
        perror("GETOPTR");
        return 1;
    }
    close(fd);
    printf("DSP_MIX_RESULT {\"value\":%d,\"frames\":%ld,\"rate\":%d,\"channels\":%d,"
           "\"format\":\"%s\",\"capacity\":%d,\"max_delay\":%d,\"min_delay_running\":%d,"
           "\"over_capacity\":%d,\"delay_after_sync\":%d,\"played_bytes\":%d,"
           "\"elapsed_ms\":%.1f}\n",
           value, written, actual_rate, channels, u8 ? "u8" : "s16le", capacity, max_delay,
           min_delay_running, over_capacity, after_sync, ptr.bytes, synced - start);
    fflush(stdout);
    return 0;
}

static int split(char *spec, char **out, int max) {
    int n = 0;
    for (char *tok = strtok(spec, " "); tok && n < max - 1; tok = strtok(NULL, " "))
        out[n++] = tok;
    out[n] = NULL;
    return n;
}

int main(int argc, char **argv) {
    if (argc >= 2 && strcmp(argv[1], "tone") == 0)
        return tone(argc - 2, argv + 2);
    if (argc >= 3 && strcmp(argv[1], "multi") == 0) {
        int children = argc - 2;
        for (int i = 0; i < children; i++) {
            pid_t pid = fork();
            if (pid < 0) {
                perror("fork");
                return 1;
            }
            if (pid == 0) {
                char *args[32];
                int n = split(argv[2 + i], args, 32);
                if (n > 0 && args[0][0] == '/') {
                    execv(args[0], args);
                    perror("execv");
                    _exit(127);
                }
                if (n > 0 && strcmp(args[0], "tone") == 0) _exit(tone(n - 1, args + 1));
                _exit(2);
            }
        }
        int failed = 0;
        for (int i = 0; i < children; i++) {
            int status = 0;
            if (wait(&status) < 0 || !WIFEXITED(status) || WEXITSTATUS(status) != 0) failed = 1;
        }
        return failed;
    }
    fprintf(stderr, "usage: dsp_mix_test tone ... | multi SPEC...\n");
    return 2;
}
