/* Each libc entry point that requests close-on-exec must leave FD_CLOEXEC
 * set, and the ones that do not request it must leave it clear. */
#define _GNU_SOURCE
#include <fcntl.h>
#include <stdio.h>
#include <unistd.h>

static int cloexec(int fd) {
    int flags = fcntl(fd, F_GETFD);
    return flags < 0 ? -1 : (flags & FD_CLOEXEC) != 0;
}

#define EXPECT(name, fd, want) do { \
    int got_ = cloexec(fd); \
    if (got_ != (want)) { printf("FAIL %s got=%d want=%d\n", name, got_, want); return 1; } \
    printf("%s ok\n", name); \
} while (0)

int main(void) {
    int plain = open("/tmp/cloexec-entry", O_RDWR | O_CREAT | O_TRUNC, 0600);
    EXPECT("open", plain, 0);
    int ce = open("/tmp/cloexec-entry", O_RDONLY | O_CLOEXEC);
    EXPECT("open O_CLOEXEC", ce, 1);
    FILE *fe = fopen("/tmp/cloexec-entry", "re");
    if (!fe) { puts("FAIL fopen re"); return 1; }
    EXPECT("fopen re", fileno(fe), 1);
    FILE *fp = fopen("/tmp/cloexec-entry", "r");
    if (!fp) { puts("FAIL fopen r"); return 1; }
    EXPECT("fopen r", fileno(fp), 0);
    FILE *fd_e = fdopen(dup(plain), "re");
    if (!fd_e) { puts("FAIL fdopen re"); return 1; }
    EXPECT("fdopen re", fileno(fd_e), 1);
    EXPECT("F_DUPFD_CLOEXEC", fcntl(plain, F_DUPFD_CLOEXEC, 20), 1);
    EXPECT("F_DUPFD", fcntl(ce, F_DUPFD, 30), 0);
    puts("PASS");
    return 0;
}
