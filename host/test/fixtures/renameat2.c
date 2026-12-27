// Renames with flags in the directory argv[1] and prints what each call says.
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/syscall.h>
#include <unistd.h>

static void put(const char *name) { close(open(name, O_CREAT | O_WRONLY, 0644)); }
static void try(const char *from, const char *to, unsigned flags) {
    long result = syscall(SYS_renameat2, AT_FDCWD, from, AT_FDCWD, to, flags);
    printf("%s %s %u: %s\n", from, to, flags, result ? strerror(errno) : "ok");
}

int main(int argc, char **argv) {
    if (argc != 2 || chdir(argv[1])) return 1;
    put("a"); put("b");
    try("a", "b", 1);
    try("a", "b", 2);
    try("a", "c", 1);
    try("missing", "b", 1);
    try("c", "b", 0);
    printf("a=%d b=%d c=%d\n", access("a", F_OK), access("b", F_OK), access("c", F_OK));
    return 0;
}
