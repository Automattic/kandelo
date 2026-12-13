/* Print what sysinfo() reports, and what libc derives from it:
 * sysconf(_SC_PHYS_PAGES), sysconf(_SC_AVPHYS_PAGES) and getloadavg(). */
#define _GNU_SOURCE

#include <errno.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/sysinfo.h>
#include <unistd.h>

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
    return 0;
}
