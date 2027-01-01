#include <dirent.h>
#include <drm/drm.h>
#include <drm/drm_mode.h>
#include <errno.h>
#include <fcntl.h>
#include <kandelo/clipboard.h>
#include <linux/input.h>
#include <netdb.h>
#include <pthread.h>
#include <sched.h>
#include <setjmp.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/epoll.h>
#include <sys/ioctl.h>
#include <sys/socket.h>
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

/* Flips a display 12 times and checks that each flip waited for a vblank. */
static int flip_guest(void)
{
    const struct timespec delay = { .tv_nsec = 1000000 };
    const __u32 connector = 3;
    static struct drm_mode_modeinfo modes[64];
    struct drm_mode_get_connector display = {
        .connector_id = connector, .count_modes = 64, .modes_ptr = (uintptr_t)modes };
    int fd = open("/dev/dri/card0", O_RDWR | O_NONBLOCK);
    if (fd < 0 || ioctl(fd, DRM_IOCTL_SET_MASTER, 0) != 0 ||
        ioctl(fd, DRM_IOCTL_MODE_GETCONNECTOR, &display) != 0 || display.count_modes == 0)
        return 1;
    /* A GPU buffer. An ordinary process gets no dumb one. */
    __u32 width = modes[0].hdisplay, height = modes[0].vdisplay;
    __u32 buffer[4] = { width, height, 0x34325258 /* XR24 */, 5 /* scanout, rendering */ };
    if (ioctl(fd, _IOWR('d', 0xe0, __u32[4]), buffer) != 0)
        return 2;
    struct drm_mode_fb_cmd2 fb = { .width = width, .height = height, .pixel_format = 0x34325258,
        .handles = { buffer[2] }, .pitches = { buffer[3] } };
    if (ioctl(fd, DRM_IOCTL_MODE_ADDFB2, &fb) != 0)
        return 3;
    struct drm_mode_crtc crtc = { .set_connectors_ptr = (uintptr_t)&connector, .count_connectors = 1,
        .crtc_id = 1, .fb_id = fb.fb_id, .mode_valid = 1, .mode = modes[0] };
    if (ioctl(fd, DRM_IOCTL_MODE_SETCRTC, &crtc) != 0)
        return 4;
    struct drm_event_vblank first, last;
    for (int flip = 0; flip < 12; flip++) {
        struct drm_mode_crtc_page_flip request = { .crtc_id = 1, .fb_id = fb.fb_id,
            .flags = DRM_MODE_PAGE_FLIP_EVENT };
        if (ioctl(fd, DRM_IOCTL_MODE_PAGE_FLIP, &request) != 0)
            return 5;
        while (read(fd, &last, sizeof last) < 0)
            if (errno != EAGAIN || nanosleep(&delay, 0) != 0)
                return 6;
        if (flip == 0)
            first = last;
    }
    /* 11 periods of 60 Hz are 183 ms, by the vblanks' own times. */
    long elapsed = ((long)last.tv_sec - (long)first.tv_sec) * 1000 + ((long)last.tv_usec - (long)first.tv_usec) / 1000;
    if (last.sequence - first.sequence < 11 || elapsed < 180 || elapsed > 2000) {
        dprintf(STDERR_FILENO, "%u vblanks in %ld ms\n", last.sequence - first.sequence, elapsed);
        return 7;
    }
    return 0;
}

/* `/shared` is a directory of the computer that runs the kernel. */
static int use_shared_directory(void)
{
    char text[32] = "";
    struct stat status, again;
    int fd = open("/shared/from-host", O_RDWR | O_APPEND);
    if (fd < 0 || read(fd, text, sizeof text) != 5 || memcmp(text, "host\n", 5))
        return 20;
    if (write(fd, "guest\n", 6) != 6 || lseek(fd, 0, SEEK_CUR) != 11 || pread(fd, text, 6, 5) != 6 ||
        memcmp(text, "guest\n", 6) || close(fd))
        return 21;

    if (mkdir("/shared/deep", 0700) || mkdir("/shared/deep/er", 0750) || chdir("/shared/deep/er"))
        return 22;
    fd = open("made", O_CREAT | O_EXCL | O_RDWR, 0640);
    if (fd < 0 || pwrite(fd, "0123456789", 10, 0) != 10 || ftruncate(fd, 4) || fsync(fd) ||
        fstat(fd, &status) || status.st_size != 4 || (status.st_mode & 07777) != 0640 || status.st_uid)
        return 23;
    if (fchmod(fd, 04711) || chown("made", 7, 8) || stat("/shared/deep/er/../er/made", &again) ||
        (again.st_mode & 07777) != 0711 || again.st_uid != 7 || again.st_gid != 8 ||
        again.st_ino != status.st_ino || again.st_dev != status.st_dev)
        return 24;
    if (open("made", O_CREAT | O_EXCL | O_WRONLY, 0600) >= 0 || errno != EEXIST)
        return 25;

    if (symlink("er/made", "../link") || readlink("../link", text, sizeof text) != 7 || memcmp(text, "er/made", 7) ||
        stat("../link", &again) || again.st_ino != status.st_ino || lstat("../link", &again) || !S_ISLNK(again.st_mode))
        return 26;
    if (link("made", "second") || rename("made", "/shared/renamed") || unlink("second") ||
        stat("made", &again) == 0 || errno != ENOENT)
        return 27;
    if (rename("/shared/renamed", "/renamed") == 0 || errno != EXDEV)
        return 28;
    const struct timespec times[2] = { { .tv_sec = 5, .tv_nsec = 6 }, { .tv_sec = -7, .tv_nsec = 8 } };
    if (utimensat(AT_FDCWD, "/shared/renamed", times, 0) || stat("/shared/renamed", &again) ||
        again.st_atim.tv_sec != 5 || again.st_mtim.tv_sec != -7 || again.st_mtim.tv_nsec != 8)
        return 29;

    /* The link leaves the directory natively. Here it names the guest's own /probe-outside, which is missing. */
    if (open("/shared/escape", O_RDONLY) >= 0 || errno != ENOENT)
        return 30;
    if (rmdir("/shared/deep") == 0 || errno != ENOTEMPTY || chdir("/") || rmdir("/shared/deep/er"))
        return 31;

    DIR *directory = opendir("/shared");
    int found = 0;
    for (struct dirent *entry; directory && (entry = readdir(directory));) {
        if (!strcmp(entry->d_name, "deep"))
            found |= entry->d_type == DT_DIR ? 1 : 64;
        if (!strcmp(entry->d_name, "renamed"))
            found |= entry->d_ino == status.st_ino ? 2 : 64;
        if (!strcmp(entry->d_name, "from-host") || !strcmp(entry->d_name, "escape"))
            found |= entry->d_name[0] == 'f' ? 4 : 8;
    }
    if (!directory || closedir(directory) || found != 15)
        return 32;
    return 0;
}

/* Waits until `fd` has one of `events`. */
static int await(int fd, unsigned events)
{
    struct epoll_event event = { .events = events };
    int set = epoll_create1(0);
    int ready = set < 0 || epoll_ctl(set, EPOLL_CTL_ADD, fd, &event) ? -1 : epoll_wait(set, &event, 1, -1);
    close(set);
    return ready == 1;
}

enum { SESSION_BYTES = 300000 };

/* Answers one client, on another computer of the session, with the sum of what it sends. */
static int session_server(void)
{
    struct sockaddr_in address = { .sin_family = AF_INET, .sin_port = htons(7000) };
    static unsigned char data[65536];
    int listener = socket(AF_INET, SOCK_STREAM | SOCK_NONBLOCK, 0);
    if (bind(listener, (struct sockaddr *)&address, sizeof address) || listen(listener, 1))
        return 50;
    puts("listening");
    fflush(stdout);
    if (!await(listener, EPOLLIN))
        return 51;
    int fd = accept4(listener, 0, 0, SOCK_NONBLOCK);
    unsigned total = 0, sum = 0;
    for (ssize_t count; (count = read(fd, data, sizeof data));) {
        if (count < 0 && (errno != EAGAIN || !await(fd, EPOLLIN)))
            return 52;
        for (ssize_t at = 0; at < count; at++)
            sum += data[at];
        total += count < 0 ? 0 : count;
    }
    /* The computer goes with this program, and the answer still arrives. */
    return total != SESSION_BYTES || dprintf(fd, "%u", sum) < 0 ? 53 : 0;
}

static int session_client(void)
{
    static unsigned char data[SESSION_BYTES];
    char answer[16] = "";
    unsigned sum = 0;
    struct addrinfo *server, hints = { .ai_family = AF_INET, .ai_socktype = SOCK_STREAM };
    if (getaddrinfo("host", "7000", &hints, &server))
        return 60;
    int fd = socket(AF_INET, SOCK_STREAM | SOCK_NONBLOCK, 0), error = -1;
    socklen_t size = sizeof error;
    if ((connect(fd, server->ai_addr, server->ai_addrlen) && errno != EINPROGRESS) || !await(fd, EPOLLOUT) ||
        getsockopt(fd, SOL_SOCKET, SO_ERROR, &error, &size) || error)
        return 61;
    for (size_t at = 0; at < sizeof data; at++)
        sum += data[at] = at * 7 + (at >> 8);
    for (size_t sent = 0; sent < sizeof data;) {
        ssize_t count = write(fd, data + sent, sizeof data - sent);
        if (count < 0 && (errno != EAGAIN || !await(fd, EPOLLOUT)))
            return 62;
        sent += count < 0 ? 0 : count;
    }
    if (shutdown(fd, SHUT_WR))
        return 63;
    size_t length = 0;
    for (ssize_t count; (count = read(fd, answer + length, sizeof answer - 1 - length));) {
        if (count < 0 && (errno != EAGAIN || !await(fd, EPOLLIN)))
            return 64;
        length += count < 0 ? 0 : count;
    }
    return strtoul(answer, 0, 10) == sum ? 0 : 65;
}

static void *compute(void *started)
{
    for (;;)
        __atomic_store_n((int *)started, 1, __ATOMIC_SEQ_CST);
}

int main(int argc, char **argv)
{
    if (argc == 1 && !strcmp(argv[0], "session-server"))
        return session_server();
    if (argc == 1 && !strcmp(argv[0], "session-client"))
        return session_client();
    if (argc == 2 && !strcmp(argv[0], "input-guest"))
        return input_guest(argv[1]);
    if (argc == 1 && !strcmp(argv[0], "flip-guest"))
        return flip_guest();
    if (argc == 1 && !strcmp(argv[0], "sound-guest"))
        return sound_guest();
    if (argc == 1 && !strcmp(argv[0], "clipboard-guest"))
        return clipboard_guest();
    if (argc == 1 && !strcmp(argv[0], "stdin-guest")) {
        char text[64];
        ssize_t length;
        while ((length = read(STDIN_FILENO, text, sizeof text)) > 0)
            if (write(STDOUT_FILENO, text, length) != length)
                return 1;
        return length == 0 ? 0 : 2;
    }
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
    if (argc == 1 && !strcmp(argv[0], "deferred-guest")) {
        char text[32];
        int fd = open("/deferred", O_RDONLY);
        ssize_t count = read(fd, text, sizeof text);
        if (count < 0)
            return errno == EIO ? 41 : 42;
        return write(STDOUT_FILENO, text, count) == count ? 0 : 43;
    }
    if (argc == 2 && !strcmp(argv[0], "saved-busy-guest")) {
        /* As the next one, but a thread that never calls the kernel is left. */
        static int started;
        pthread_t thread;
        if (pthread_create(&thread, 0, compute, &started) != 0)
            return 53;
        while (!__atomic_load_n(&started, __ATOMIC_SEQ_CST))
            sched_yield();
        argv[0] = "saved-guest";
    }
    if (argc == 2 && !strcmp(argv[0], "saved-guest")) {
        /* Print what earlier guests added, then add a line. */
        char text[64];
        int fd = open("/probe", O_RDWR);
        ssize_t count = read(fd, text, sizeof text);
        if (count < 0 || write(STDOUT_FILENO, text, count) != count)
            return 51;
        ssize_t length = strlen(argv[1]);
        return write(fd, argv[1], length) == length && write(fd, "\n", 1) == 1 && close(fd) == 0 ? 0 : 52;
    }
    if (argc == 1 && !strcmp(argv[0], "directory-guest"))
        return use_shared_directory();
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
