/* Print what sysinfo() reports, what libc derives from it
 * (sysconf(_SC_PHYS_PAGES), sysconf(_SC_AVPHYS_PAGES) and getloadavg()), and
 * what /proc and the boot clock say of the same. */
#define _GNU_SOURCE

#include <errno.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/sysinfo.h>
#include <time.h>
#include <unistd.h>

/* The first `lines` lines of a file, each as "<path>: <line>". */
static void show(const char *path, int lines) {
    char line[256];
    FILE *file = fopen(path, "r");
    if (file == NULL) {
        printf("%s: errno=%d\n", path, errno);
        return;
    }
    while (lines-- > 0 && fgets(line, sizeof line, file)) printf("%s: %s", path, line);
    fclose(file);
}

int main(void) {
    struct sysinfo info;
    errno = 0;
    if (sysinfo(&info) != 0) {
        printf("sysinfo-error errno=%d\n", errno);
        return 0;
    }
    unsigned long long unit = info.mem_unit;
    printf("total=%llu free=%llu unit=%u loads=%lu,%lu,%lu procs=%u uptime=%ld\n",
           (unsigned long long)info.totalram * unit,
           (unsigned long long)info.freeram * unit, info.mem_unit,
           info.loads[0], info.loads[1], info.loads[2], info.procs,
           info.uptime);

    unsigned long long page = (unsigned long long)sysconf(_SC_PAGESIZE);
    printf("phys=%llu avphys=%llu\n",
           (unsigned long long)sysconf(_SC_PHYS_PAGES) * page,
           (unsigned long long)sysconf(_SC_AVPHYS_PAGES) * page);

    double loads[3];
    int count = getloadavg(loads, 3);
    printf("getloadavg=%d %.2f %.2f %.2f\n", count, loads[0], loads[1], loads[2]);

    /* The boot clock and timers on it count from when the computer booted. */
    struct timespec up;
    struct itimerspec in_ten = {0};
    timer_t timer;
    struct sigevent silent = {.sigev_notify = SIGEV_NONE};
    clock_gettime(CLOCK_BOOTTIME, &up);
    in_ten.it_value.tv_sec = up.tv_sec + 10;
    timer_create(CLOCK_BOOTTIME, &silent, &timer);
    timer_settime(timer, TIMER_ABSTIME, &in_ten, NULL);
    timer_gettime(timer, &in_ten);
    printf("boottime=%lld timer=%lld\n", (long long)up.tv_sec, (long long)in_ten.it_value.tv_sec);

    show("/proc/meminfo", 2);
    show("/proc/loadavg", 1);
    show("/proc/uptime", 1);
    show("/proc/stat", 1);
    return 0;
}
