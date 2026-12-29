/* WHY C: these are the calls of a program, through libc. Tries to change
 * everything below the directory it is given, and prints what each call says. */
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/statvfs.h>
#include <unistd.h>

static void say(const char *call, long result) {
    printf("%s: %s\n", call, result < 0 ? strerror(errno) : "done");
}

int main(int argc, char **argv) {
    char bytes[8] = "";
    struct statvfs about;
    if (argc != 2 || chdir(argv[1]) != 0) return 2;

    say("open to write", open("file", O_WRONLY));
    say("open to empty", open("file", O_RDONLY | O_TRUNC));
    say("open to create", open("new", O_RDWR | O_CREAT, 0644));
    say("truncate", truncate("file", 0));
    say("mkdir", mkdir("new", 0755));
    say("mkdir of a directory", mkdir("directory", 0755));
    say("rmdir", rmdir("directory"));
    say("unlink", unlink("file"));
    say("rename", rename("file", "new"));
    say("link", link("file", "new"));
    say("symlink", symlink("file", "new"));
    say("mkfifo", mkfifo("new", 0600));
    say("chmod", chmod("file", 0600));
    say("chown", chown("file", 1, 1));
    say("utimensat", utimensat(AT_FDCWD, "file", NULL, 0));
    say("access to write", access("file", W_OK));

    int fd = open("file", O_RDONLY | O_CREAT, 0644);
    say("open to read", fd);
    say("fchmod", fchmod(fd, 0600));
    say("fchown", fchown(fd, 1, 1));
    say("futimens", futimens(fd, NULL));
    say("shared mapping to write",
        mmap(NULL, 4, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0) == MAP_FAILED ? -1 : 0);
    say("access to read", access("file", R_OK));
    say("read", read(fd, bytes, 4));
    say("fstatvfs", fstatvfs(fd, &about));
    printf("contents %s, read-only %d\n", bytes, (about.f_flag & ST_RDONLY) != 0);
    return 0;
}
