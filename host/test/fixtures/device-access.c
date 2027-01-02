/*
 * device-access DEVICE -- what the user who runs this can do with a device
 * of the person at the computer.
 *
 * Prints the device's owner, group and mode, whether access() allows reading,
 * and whether it opens. If it opens, prints READY and then what a program gets
 * out of it: the next key, the next offered text, the screen, or sound.
 *
 * With an octal mode behind the device it only gives the device this mode, or
 * prints why it may not.
 */
#include <errno.h>
#include <fcntl.h>
#include <kandelo/clipboard.h>
#include <linux/fb.h>
#include <linux/input.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/soundcard.h>
#include <sys/stat.h>
#include <unistd.h>

#define DRM_IOCTL_SET_MASTER _IO('d', 0x1e)

static int use(const char *device, int fd)
{
    if (strcmp(device, "/dev/input/event0") == 0) {
        struct input_event event;
        while (read(fd, &event, sizeof event) == sizeof event) {
            if (event.type == EV_KEY) {
                printf("key %d:%d\n", event.code, event.value);
                return 0;
            }
        }
    } else if (strcmp(device, "/dev/kandelo/clipboard") == 0) {
        struct kandelo_clipboard_record header;
        char text[256] = "";
        if (read(fd, &header, sizeof header) == sizeof header && header.len < sizeof text
            && read(fd, text, header.len) == (ssize_t)header.len) {
            struct kandelo_clipboard_ack ack = { .seq = header.seq, .status = 0 };
            printf("text %s\n", text);
            return write(fd, &ack, sizeof ack) == sizeof ack ? 0 : 1;
        }
    } else if (strcmp(device, "/dev/fb0") == 0) {
        struct fb_fix_screeninfo fixed;
        if (ioctl(fd, FBIOGET_FSCREENINFO, &fixed) == 0
            && mmap(NULL, fixed.smem_len, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0) != MAP_FAILED) {
            printf("holds the screen\n");
            return 0;
        }
    } else if (strcmp(device, "/dev/dri/card0") == 0) {
        if (ioctl(fd, DRM_IOCTL_SET_MASTER, 0) == 0) {
            printf("holds the display\n");
            return 0;
        }
    } else if (strcmp(device, "/dev/dsp") == 0) {
        static const char silence[1024];
        if (write(fd, silence, sizeof silence) == sizeof silence && ioctl(fd, SNDCTL_DSP_SYNC, 0) == 0) {
            printf("plays\n");
            return 0;
        }
    } else {
        return 0;
    }
    perror(device);
    return 1;
}

int main(int argc, char **argv)
{
    struct stat st;

    if (argc == 3) {
        if (chmod(argv[1], (mode_t)strtoul(argv[2], NULL, 8)) == 0)
            return 0;
        printf("%s\n", strerror(errno));
        return 1;
    }
    if (argc != 2)
        return 2;
    if (stat(argv[1], &st)) {
        perror(argv[1]);
        return 1;
    }
    int allowed = access(argv[1], R_OK) == 0;
    int fd = open(argv[1], O_RDWR);
    printf("%u:%u %o access=%d %s\n", (unsigned)st.st_uid, (unsigned)st.st_gid,
           (unsigned)(st.st_mode & 07777), allowed, fd >= 0 ? "opened" : strerror(errno));
    if (fd < 0) {
        fflush(stdout);
        return 0;
    }
    printf("READY\n");
    fflush(stdout);
    return use(argv[1], fd);
}
