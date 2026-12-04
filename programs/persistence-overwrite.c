#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stddef.h>
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/statvfs.h>
#include <sys/un.h>
#include <time.h>
#include <unistd.h>

static unsigned char large_write[2 * 1024 * 1024];
static unsigned char verify_buffer[4096];

int main(int argc, char **argv) {
    if (argc >= 2 && (strcmp(argv[1], "inode-history") == 0 || strcmp(argv[1], "verify-inode-history") == 0)) {
        int creating = strcmp(argv[1], "inode-history") == 0;
        if (creating) {
            for (unsigned int index = 0; index < 128; index++) {
                unsigned int kind = index % 5;
                if (kind == 1 && mkdir("/history", 0700) != 0) return 1;
                if (kind <= 1) {
                    const char *path = kind == 0 ? "/history" : "/history/child";
                    int fd = open(path, O_CREAT | O_EXCL | O_RDWR, 0600);
                    if (fd < 0 || write(fd, "orphan", 6) != 6 || fsync(fd) != 0 || close(fd) != 0 || unlink(path) != 0) return 2;
                    if (kind == 1 && rmdir("/history") != 0) return 3;
                } else {
                    if (kind == 2 && symlink("state", "/history") != 0) return 4;
                    if (kind == 3 && mkfifo("/history", 0600) != 0) return 5;
                    if (kind == 4) {
                        int fd = socket(AF_UNIX, SOCK_STREAM, 0);
                        struct sockaddr_un address = { .sun_family = AF_UNIX };
                        strcpy(address.sun_path, "/history");
                        if (fd < 0 || bind(fd, (struct sockaddr *)&address, sizeof(address)) != 0 || close(fd) != 0) return 6;
                    }
                    if (unlink("/history") != 0) return 7;
                }
            }
            int fd = open("/history-live", O_CREAT | O_EXCL | O_RDWR, 0600);
            if (fd < 0 || write(fd, "kept", 4) != 4 || fsync(fd) != 0 || close(fd) != 0) return 8;
        }
        struct stat metadata;
        if (lstat("/history", &metadata) != -1 || errno != ENOENT) return 11;
        int fd = open("/history-live", O_RDONLY);
        char content[4];
        if (fd < 0 || read(fd, content, sizeof(content)) != sizeof(content) || memcmp(content, "kept", 4) != 0 || close(fd) != 0) return 12;
        for (unsigned int index = 0; index < 7; index++) {
            char path[40];
            if (snprintf(path, sizeof(path), "/history-kept-%02u", index) < 0) return 13;
            int flags = creating ? O_CREAT | O_EXCL | O_RDWR : O_RDONLY;
            fd = open(path, flags, 0600);
            if (fd < 0) return 14;
            if (creating) {
                if (write(fd, "kept", 4) != 4 || fsync(fd) != 0) return 15;
            } else if (read(fd, content, sizeof(content)) != sizeof(content) || memcmp(content, "kept", 4) != 0) return 16;
            if (close(fd) != 0) return 17;
        }
        if (creating) {
            if (symlink("state", "/history") != 0 || unlink("/history") != 0) return 9;
            int directory = open("/", O_RDONLY | O_DIRECTORY);
            if (directory < 0 || fsync(directory) != 0 || close(directory) != 0) return 10;
        }
        puts(creating ? "INODE_HISTORY_SYNCED" : "INODE_HISTORY_VERIFIED");
        return 0;
    }
    if (argc >= 2 && (strcmp(argv[1], "rename-metadata") == 0 || strcmp(argv[1], "verify-rename-metadata") == 0)) {
        int creating = strcmp(argv[1], "rename-metadata") == 0;
        for (unsigned int index = 0; index < 32; index++) {
            char original[40];
            char renamed[40];
            struct stat metadata;
            if (snprintf(original, sizeof(original), "/base-rename-%03u", index) < 0 ||
                snprintf(renamed, sizeof(renamed), "/next-rename-%03u", index) < 0) return 1;
            if (creating && rename(original, renamed) != 0) {
                fprintf(stderr, "rename metadata admission errno=%d index=%u\n", errno, index);
                return 2;
            }
            if (lstat(original, &metadata) != -1 || errno != ENOENT ||
                lstat(renamed, &metadata) != 0 || !S_ISREG(metadata.st_mode) || metadata.st_nlink != 1 || metadata.st_size != 0) return 3;
        }
        if (creating) {
            int directory = open("/", O_RDONLY | O_DIRECTORY);
            if (directory < 0 || fsync(directory) != 0 || close(directory) != 0) return 4;
        }
        puts(creating ? "RENAME_METADATA_SYNCED" : "RENAME_METADATA_VERIFIED");
        return 0;
    }
    if (argc >= 2 && (strcmp(argv[1], "many-fifos") == 0 || strcmp(argv[1], "verify-many-fifos") == 0)) {
        int creating = strcmp(argv[1], "many-fifos") == 0;
        for (unsigned int index = 0; index < 1024; index++) {
            char path[40];
            struct stat metadata;
            if (snprintf(path, sizeof(path), "/cold-fifo-%04u", index) < 0) return 1;
            if (creating && mkfifo(path, 0600) != 0) return 2;
            if (lstat(path, &metadata) != 0 || !S_ISFIFO(metadata.st_mode) || metadata.st_nlink != 1 || metadata.st_size != 0) return 3;
            if (!creating) {
                int fd = open(path, O_RDWR | O_NONBLOCK);
                unsigned char byte = (unsigned char)index;
                unsigned char actual = 0;
                if (fd < 0 || write(fd, &byte, 1) != 1 || read(fd, &actual, 1) != 1 || actual != byte || close(fd) != 0) return 4;
            }
        }
        if (!creating) {
            puts("INACTIVE_FIFOS_VERIFIED");
            return 0;
        }
        int directory = open("/", O_RDONLY | O_DIRECTORY);
        if (directory < 0 || fsync(directory) != 0 || close(directory) != 0) return 5;
        struct statvfs before;
        if (statvfs("/", &before) != 0) return 14;
        int descriptors[512];
        unsigned int count = 0;
        for (; count < 512; count++) {
            char path[40];
            if (snprintf(path, sizeof(path), "/cold-fifo-%04u", count) < 0) return 6;
            int fd = open(path, O_RDWR | O_NONBLOCK);
            if (fd < 0) {
                if (errno != ENOMEM) { fprintf(stderr, "FIFO buffer admission errno=%d\n", errno); return 7; }
                break;
            }
            descriptors[count] = fd;
        }
        if (count < 2 || count == 512) return 8;
        int path_only = open("/cold-fifo-0000", O_PATH);
        if (path_only < 0 || write(descriptors[0], "volatile", 8) != 8 || close(descriptors[0]) != 0) return 9;
        int replacement = open("/cold-fifo-0511", O_RDWR | O_NONBLOCK);
        if (replacement < 0) return 10;
        for (unsigned int index = 1; index < count; index++) if (close(descriptors[index]) != 0) return 11;
        if (close(replacement) != 0) return 12;
        int reopened = open("/cold-fifo-0000", O_RDWR | O_NONBLOCK);
        unsigned char byte = 0;
        if (reopened < 0 || read(reopened, &byte, 1) != -1 || errno != EAGAIN || close(reopened) != 0 || close(path_only) != 0) return 13;
        struct statvfs after;
        if (statvfs("/", &after) != 0 || after.f_bfree != before.f_bfree || after.f_ffree != before.f_ffree) return 15;
        printf("FIFO_BUFFER_QUOTA_RECOVERED count=%u\n", count);
        return 0;
    }
    if (argc >= 2 && strcmp(argv[1], "metadata-quota") == 0) {
        unsigned int count = 0;
        for (; count < 128; count++) {
            char path[40];
            if (snprintf(path, sizeof(path), "/metadata-quota-%03u", count) < 0) return 1;
            int created = open(path, O_CREAT | O_EXCL | O_RDWR, 0600);
            if (created < 0) {
                if (errno != ENOMEM) { fprintf(stderr, "metadata admission errno=%d\n", errno); return 2; }
                break;
            }
            if (close(created) != 0) return 3;
        }
        if (count < 2 || count == 128) return 4;
        char last[40];
        if (snprintf(last, sizeof(last), "/metadata-quota-%03u", count - 1) < 0 || unlink(last) != 0) return 5;
        int marker = open("/q", O_CREAT | O_EXCL | O_RDWR, 0600);
        if (marker < 0 || write(marker, &count, sizeof(count)) != sizeof(count) || fsync(marker) != 0 || close(marker) != 0) return 6;
        puts("METADATA_QUOTA_RECOVERED");
        return 0;
    }
    if (argc >= 2 && strcmp(argv[1], "verify-metadata-quota") == 0) {
        unsigned int count = 0;
        int marker = open("/q", O_RDONLY);
        if (marker < 0 || read(marker, &count, sizeof(count)) != sizeof(count) || close(marker) != 0 || count < 2 || count >= 128) return 7;
        for (unsigned int index = 0; index < count; index++) {
            char path[40];
            struct stat metadata;
            if (snprintf(path, sizeof(path), "/metadata-quota-%03u", index) < 0) return 8;
            int status = lstat(path, &metadata);
            if (index + 1 == count) {
                if (status != -1 || errno != ENOENT) return 9;
            } else if (status != 0 || !S_ISREG(metadata.st_mode) || metadata.st_size != 0) return 10;
        }
        puts("METADATA_QUOTA_VERIFIED");
        return 0;
    }
    if (argc >= 2 && strcmp(argv[1], "logical-mmap-capacity") == 0) {
        const off_t offset = 9LL * 1024 * 1024 * 1024;
        int filler = open("/mapped-capacity-filler", O_CREAT | O_TRUNC | O_RDWR, 0600);
        if (filler < 0) return 226;
        memset(verify_buffer, 0, sizeof(verify_buffer));
        for (int index = 0; index < 3; index++) {
            char path[40];
            if (snprintf(path, sizeof(path), "/mapped-capacity-%d", index) < 0) return 227;
            int mapped_fd = open(path, O_CREAT | O_TRUNC | O_RDWR, 0600);
            if (mapped_fd < 0 || ftruncate(mapped_fd, offset + 8192) != 0) return 228;
            if (ftruncate(filler, 0) != 0 || lseek(filler, 0, SEEK_SET) != 0) return 229;
            int full = 0;
            for (int blocks = 0; blocks < 16384; blocks++) {
                ssize_t written = write(filler, verify_buffer, sizeof(verify_buffer));
                if (written == -1 && errno == ENOSPC) { full = 1; break; }
                if (written != (ssize_t)sizeof(verify_buffer)) return 230;
            }
            if (!full) return 231;
            char *mapped = mmap(NULL, 4096, PROT_READ | PROT_WRITE, MAP_SHARED, mapped_fd, offset);
            if (mapped == MAP_FAILED) return 232;
            mapped[0] = (char)('M' + index);
            int result = index == 0 ? msync(mapped, 4096, MS_SYNC)
                : index == 1 ? fsync(mapped_fd) : fdatasync(mapped_fd);
            if (result != -1 || errno != ENOSPC) {
                fprintf(stderr, "mapped capacity operation %d: result=%d errno=%d\n", index, result, errno);
                return 233;
            }
            if (mapped[0] != (char)('M' + index)) return 234;
            if (ftruncate(filler, 0) != 0) return 235;
            result = index == 0 ? msync(mapped, 4096, MS_SYNC)
                : index == 1 ? fsync(mapped_fd) : fdatasync(mapped_fd);
            if (index != 0) {
                // The failed writeback is also reported once as historical
                // EIO to the file description and its active mapping.
                if (result != -1 || errno != EIO) return 236;
                result = index == 1 ? fsync(mapped_fd) : fdatasync(mapped_fd);
                if (result != 0 || msync(mapped, 4096, MS_SYNC) != -1 || errno != EIO) return 236;
            } else if (result != 0) {
                return 236;
            }
            if (munmap(mapped, 4096) != 0) {
                fprintf(stderr, "mapped capacity munmap %d: errno=%d\n", index, errno);
                return 237;
            }
            // msync reported the failure to the mapping. The open file
            // description observes the same failed writeback once on close.
            // fsync/fdatasync already reported it to the description.
            result = close(mapped_fd);
            if (index == 0 ? (result != -1 || errno != EIO) : result != 0) {
                fprintf(stderr, "mapped capacity close %d: result=%d errno=%d\n", index, result, errno);
                return 237;
            }
            if (fcntl(mapped_fd, F_GETFD) != -1 || errno != EBADF) return 237;
        }
        if (close(filler) != 0 || unlink("/mapped-capacity-filler") != 0) return 238;
        puts("MAPPED_CAPACITY_RECOVERED");
        return 0;
    }
    if (argc >= 2 && strcmp(argv[1], "verify-logical-mmap-capacity") == 0) {
        for (int index = 0; index < 3; index++) {
            char path[40];
            if (snprintf(path, sizeof(path), "/mapped-capacity-%d", index) < 0) return 239;
            int mapped_fd = open(path, O_RDONLY);
            char bytes[8];
            if (mapped_fd < 0 || pread(mapped_fd, bytes, sizeof(bytes), 9LL * 1024 * 1024 * 1024) != sizeof(bytes)) return 240;
            if (bytes[0] != (char)('M' + index)) return 241;
            for (int byte = 1; byte < 8; byte++) if (bytes[byte] != 0) return 242;
            if (close(mapped_fd) != 0) return 243;
        }
        puts("MAPPED_CAPACITY_VERIFIED");
        return 0;
    }
    if (argc >= 2 && (strcmp(argv[1], "many-timestamps") == 0
        || strcmp(argv[1], "verify-many-timestamps") == 0)) {
        int verify = strcmp(argv[1], "verify-many-timestamps") == 0;
        for (int index = 0; index < 65; index++) {
            char path[32];
            if (snprintf(path, sizeof(path), "/timestamp-%02d", index) < 0) return 208;
            int fd = open(path, verify ? O_RDONLY : O_CREAT | O_EXCL | O_RDWR, 0644);
            if (fd < 0) return 209;
            char expected = (char)('A' + index % 26);
            if (verify) {
                char actual;
                if (read(fd, &actual, 1) != 1 || actual != expected) return 210;
            } else {
                if (write(fd, &expected, 1) != 1) return 211;
                if (index == 64 && fsync(fd) != 0) return 212;
            }
            if (close(fd) != 0) return 213;
        }
        return 0;
    }
    if (argc >= 2 && strcmp(argv[1], "quota-rename") == 0) {
        if (rename("/state", "/quota-renamed") != -1 || errno != ENOSPC) return 203;
        struct stat metadata;
        if (lstat("/quota-renamed", &metadata) != -1 || errno != ENOENT) return 204;
        int fd = open("/state", O_RDONLY);
        if (fd < 0) return 205;
        char bytes[8];
        if (read(fd, bytes, sizeof(bytes)) != (ssize_t)sizeof(bytes)
            || memcmp(bytes, "abcdefgh", sizeof(bytes)) != 0) return 206;
        return close(fd) == 0 ? 0 : 207;
    }
    if (argc >= 2 && (strcmp(argv[1], "quota-link") == 0
        || strcmp(argv[1], "quota-unlink") == 0)) {
        int linking = strcmp(argv[1], "quota-link") == 0;
        if ((linking ? link("/state", "/quota-linked") : unlink("/state")) != -1
            || errno != ENOSPC) return 214;
        struct stat metadata;
        if (lstat("/state", &metadata) != 0 || metadata.st_nlink != 1) return 215;
        if (linking && (lstat("/quota-linked", &metadata) != -1 || errno != ENOENT)) return 216;
        int fd = open("/state", O_RDONLY);
        if (fd < 0) return 217;
        char bytes[8];
        if (read(fd, bytes, sizeof(bytes)) != (ssize_t)sizeof(bytes)
            || memcmp(bytes, "abcdefgh", sizeof(bytes)) != 0) return 218;
        return close(fd) == 0 ? 0 : 219;
    }
    if (argc >= 2 && (strcmp(argv[1], "verify-quota-link") == 0
        || strcmp(argv[1], "verify-quota-unlink") == 0)) {
        int linking = strcmp(argv[1], "verify-quota-link") == 0;
        struct stat state_metadata;
        int state_exists = lstat("/state", &state_metadata) == 0;
        if (!state_exists && errno != ENOENT) return 220;
        struct stat linked_metadata;
        int linked_exists = lstat("/quota-linked", &linked_metadata) == 0;
        if (!linked_exists && errno != ENOENT) return 221;
        if (linking) {
            if (!state_exists) return 222;
            if (state_metadata.st_nlink != (linked_exists ? 2 : 1)) return 223;
            if (linked_exists && (linked_metadata.st_ino != state_metadata.st_ino
                || linked_metadata.st_nlink != 2)) return 224;
        } else if (linked_exists || (state_exists && state_metadata.st_nlink != 1)) {
            return 225;
        }
        return 0;
    }
    if (argc >= 2 && (strcmp(argv[1], "snapshot-dense-reextend") == 0
        || strcmp(argv[1], "verify-snapshot-dense-reextend") == 0)) {
        const off_t offset = 512LL * 1024 * 1024 + 7;
        if (strcmp(argv[1], "snapshot-dense-reextend") == 0) {
            int fd = open("/snapshot-dense-base", O_RDWR);
            if (fd < 0) return 192;
            if (ftruncate(fd, 0) != 0) return 193;
            if (ftruncate(fd, offset + 4) != 0) return 194;
            if (pwrite(fd, "TAIL", 4, offset) != 4) return 195;
            if (fsync(fd) != 0) return 196;
            return close(fd) == 0 ? 0 : 197;
        }
        int fd = open("/snapshot-dense-base", O_RDONLY);
        if (fd < 0) return 198;
        struct stat metadata;
        if (fstat(fd, &metadata) != 0 || metadata.st_size != offset + 4) return 199;
        char bytes[6];
        if (pread(fd, bytes, sizeof(bytes), offset - 2) != (ssize_t)sizeof(bytes)
            || memcmp(bytes, "\0\0TAIL", sizeof(bytes)) != 0) return 200;
        if (pread(fd, bytes, 1, 0) != 1 || bytes[0] != 0) return 201;
        return close(fd) == 0 ? 0 : 202;
    }
    if (argc >= 2 && (strcmp(argv[1], "snapshot-sparse") == 0
        || strcmp(argv[1], "verify-snapshot-sparse") == 0)) {
        const off_t offset = 9LL * 1024 * 1024 * 1024 + 7;
        if (strcmp(argv[1], "snapshot-sparse") == 0) {
            int fd = open("/snapshot-sparse", O_CREAT | O_EXCL | O_RDWR, 0640);
            if (fd < 0) return 184;
            if (pwrite(fd, "TAIL", 4, offset) != 4) return 185;
            if (fsync(fd) != 0) return 186;
            return close(fd) == 0 ? 0 : 187;
        }
        int fd = open("/snapshot-sparse", O_RDONLY);
        if (fd < 0) return 188;
        struct stat metadata;
        if (fstat(fd, &metadata) != 0 || metadata.st_size != offset + 4) return 189;
        char bytes[6];
        if (pread(fd, bytes, sizeof(bytes), offset - 2) != (ssize_t)sizeof(bytes)
            || memcmp(bytes, "\0\0TAIL", sizeof(bytes)) != 0) return 190;
        return close(fd) == 0 ? 0 : 191;
    }
    if (argc >= 2 && (strcmp(argv[1], "sync") == 0 || strcmp(argv[1], "syncfs") == 0)) {
        int fd = open("/state", O_RDWR);
        if (fd < 0) return 172;
        if (pwrite(fd, "XY", 2, 0) != 2) return 173;
        if (strcmp(argv[1], "syncfs") == 0) {
            if (syncfs(fd) != 0) return 174;
        } else {
            sync();
        }
        return close(fd) == 0 ? 0 : 175;
    }
    if (argc >= 2 && (strcmp(argv[1], "mmap-sync") == 0
        || strcmp(argv[1], "mmap-syncfs") == 0
        || strcmp(argv[1], "mmap-sync-all") == 0
        || strcmp(argv[1], "mmap-fsync") == 0
        || strcmp(argv[1], "mmap-fdatasync") == 0)) {
        int fd = open("/state", O_RDWR);
        if (fd < 0) return 167;
        char *mapped = mmap(NULL, 4096, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
        if (mapped == MAP_FAILED) return 168;
        mapped[0] = 'M';
        mapped[1] = 'S';
        if (strcmp(argv[1], "mmap-sync") == 0) {
            if (msync(mapped, 4096, MS_SYNC) != 0) return 169;
        } else if (strcmp(argv[1], "mmap-syncfs") == 0) {
            if (syncfs(fd) != 0) return 176;
        } else if (strcmp(argv[1], "mmap-fsync") == 0) {
            if (fsync(fd) != 0) return 177;
        } else if (strcmp(argv[1], "mmap-fdatasync") == 0) {
            if (fdatasync(fd) != 0) return 178;
        } else {
            sync();
        }
        if (munmap(mapped, 4096) != 0) return 170;
        return close(fd) == 0 ? 0 : 171;
    }
    int change_config = argc >= 2 && strcmp(argv[1], "change-boot-config") == 0;
    int restore_config = argc >= 2 && strcmp(argv[1], "restore-boot-config") == 0;
    if (change_config || restore_config) {
        int fd = open("/etc/kandelo/demo.json", O_RDWR);
        if (fd < 0) return 152;
        char bytes[4096];
        ssize_t count = pread(fd, bytes, sizeof(bytes) - 1, 0);
        if (count <= 0) return 153;
        bytes[count] = '\0';
        char *match = strstr(bytes, change_config
            ? "\"defaultProfile\":\"probe\""
            : "\"defaultProfile\":\"other\"");
        if (match == NULL) return 154;
        off_t offset = match - bytes + strlen("\"defaultProfile\":\"");
        if (pwrite(fd, change_config ? "other" : "probe", 5, offset) != 5) return 155;
        return fsync(fd) == 0 && close(fd) == 0 ? 0 : 156;
    }
    int change_session = argc >= 2 && strcmp(argv[1], "change-terminal-session") == 0;
    int restore_session = argc >= 2 && strcmp(argv[1], "restore-terminal-session") == 0;
    if (change_session || restore_session) {
        int fd = open("/etc/kandelo/experimental-terminal-session.json", O_RDWR);
        if (fd < 0) return 157;
        char bytes[4096];
        ssize_t count = pread(fd, bytes, sizeof(bytes) - 1, 0);
        if (count <= 0) return 158;
        bytes[count] = '\0';
        char *path = strstr(bytes, "persistence-overwrite");
        char *argv = path == NULL ? NULL : strstr(path + 1,
            change_session ? "persistence-overwrite" : "persistence-overwritE");
        if (argv == NULL) return 159;
        off_t offset = argv - bytes + strlen("persistence-overwrite") - 1;
        if (pwrite(fd, change_session ? "E" : "e", 1, offset) != 1) return 160;
        return fsync(fd) == 0 && close(fd) == 0 ? 0 : 161;
    }
    if (argc >= 2 && strcmp(argv[1], "change-dinit-closure") == 0) {
        int fd = open("/etc/dinit.d/boot", O_RDWR);
        if (fd < 0) return 162;
        char bytes[4096];
        ssize_t count = pread(fd, bytes, sizeof(bytes) - 1, 0);
        if (count <= 0) return 163;
        bytes[count] = '\0';
        char *match = strstr(bytes, "depends-on = alpha");
        if (match == NULL) return 164;
        off_t offset = match - bytes + strlen("depends-on = ");
        if (pwrite(fd, "bravo", 5, offset) != 5) return 165;
        return fsync(fd) == 0 && close(fd) == 0 ? 0 : 166;
    }
    if (argc >= 2 && strcmp(argv[1], "create-socket") == 0) {
        int fd = socket(AF_UNIX, SOCK_STREAM, 0);
        if (fd < 0) return 145;
        struct sockaddr_un address = {0};
        address.sun_family = AF_UNIX;
        strcpy(address.sun_path, "/persistent-socket");
        socklen_t length = offsetof(struct sockaddr_un, sun_path) + strlen(address.sun_path) + 1;
        if (bind(fd, (const struct sockaddr *)&address, length) != 0) return 146;
        return close(fd) == 0 ? 0 : 147;
    }
    if (argc >= 2 && strcmp(argv[1], "verify-socket") == 0) {
        struct stat metadata;
        if (lstat("/persistent-socket", &metadata) != 0 || !S_ISSOCK(metadata.st_mode)) return 148;
        int fd = socket(AF_UNIX, SOCK_STREAM, 0);
        if (fd < 0) return 149;
        struct sockaddr_un address = {0};
        address.sun_family = AF_UNIX;
        strcpy(address.sun_path, "/persistent-socket");
        socklen_t length = offsetof(struct sockaddr_un, sun_path) + strlen(address.sun_path) + 1;
        if (connect(fd, (const struct sockaddr *)&address, length) != -1 || errno != ECONNREFUSED) return 150;
        return close(fd) == 0 ? 0 : 151;
    }
    if (argc >= 2 && strcmp(argv[1], "create-fifo") == 0) {
        return mkfifo("/persistent-fifo", 0640) == 0 ? 0 : 142;
    }
    if (argc >= 2 && strcmp(argv[1], "verify-fifo") == 0) {
        struct stat metadata;
        if (lstat("/persistent-fifo", &metadata) != 0 || !S_ISFIFO(metadata.st_mode)
            || (metadata.st_mode & 0777) != 0640) return 143;
        int fd = open("/persistent-fifo", O_RDONLY | O_NONBLOCK);
        return fd >= 0 && close(fd) == 0 ? 0 : 144;
    }
    if (argc >= 2 && strcmp(argv[1], "quota-write") == 0) {
        int fd = open("/state", O_RDWR);
        if (fd < 0) return 108;
        if (pwrite(fd, "XY", 2, 0) != 2) return 109;
        if (fsync(fd) != -1 || errno != ENOSPC) return 110;
        char bytes[2];
        if (pread(fd, bytes, sizeof(bytes), 0) != (ssize_t)sizeof(bytes) || memcmp(bytes, "XY", 2) != 0) return 111;
        close(fd);
        return 0;
    }
    if (argc >= 2 && (strcmp(argv[1], "quota-mmap-fsync") == 0
        || strcmp(argv[1], "quota-mmap-fdatasync") == 0)) {
        int fd = open("/state", O_RDWR);
        if (fd < 0) return 179;
        char *mapped = mmap(NULL, 4096, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
        if (mapped == MAP_FAILED) return 180;
        mapped[0] = 'X';
        mapped[1] = 'Y';
        int result = strcmp(argv[1], "quota-mmap-fsync") == 0 ? fsync(fd) : fdatasync(fd);
        if (result != -1 || errno != ENOSPC) return 181;
        char bytes[2];
        if (pread(fd, bytes, sizeof(bytes), 0) != (ssize_t)sizeof(bytes)
            || memcmp(bytes, "XY", sizeof(bytes)) != 0) return 182;
        if (munmap(mapped, 4096) != 0) return 183;
        return close(fd) == 0 ? 0 : 184;
    }
    if (argc >= 2 && strcmp(argv[1], "quota-evict") == 0) {
        int fd = open("/large", O_RDWR);
        if (fd < 0) return 112;
        const size_t cached_bytes = 64 * 4096;
        memset(large_write, 'X', cached_bytes + 4096);
        if (pwrite(fd, large_write, cached_bytes + 4096, 0) != (ssize_t)cached_bytes) return 113;
        if (fdatasync(fd) != -1 || errno != ENOSPC) return 114;
        unsigned char first;
        unsigned char unwritten;
        if (pread(fd, &first, 1, 0) != 1 || first != 'X') return 115;
        if (pread(fd, &unwritten, 1, cached_bytes) != 1 || unwritten != 0) return 116;
        close(fd);
        return 0;
    }
    int set_metadata = argc >= 2 && strcmp(argv[1], "set-metadata") == 0;
    int verify_metadata = argc >= 2 && strcmp(argv[1], "verify-metadata") == 0;
    if (set_metadata || verify_metadata) {
        const char *base_path = access("/state", F_OK) == 0 ? "/state" : "/alias";
        if (set_metadata) {
            int fd = open("/created-link", O_RDONLY);
            if (fd < 0) return 94;
            if (fchmod(fd, 0600) != 0 || close(fd) != 0) return 95;
            const struct timespec times[2] = {{123456, 234}, {234567, 345}};
            if (utimensat(AT_FDCWD, "/created-link", times, 0) != 0) return 96;
            if (chmod(base_path, 0640) != 0) return 214;
            const struct timespec base_times[2] = {{345678, 456}, {456789, 567}};
            return utimensat(AT_FDCWD, base_path, base_times, 0) == 0 ? 0 : 215;
        }
        struct stat metadata;
        if (stat("/created-link", &metadata) != 0) return 97;
        if ((metadata.st_mode & 0777) != 0600 || metadata.st_atim.tv_sec != 123456 || metadata.st_atim.tv_nsec != 234) return 98;
        if (metadata.st_mtim.tv_sec != 234567 || metadata.st_mtim.tv_nsec != 345) return 99;
        if (stat(base_path, &metadata) != 0) return 216;
        if ((metadata.st_mode & 0777) != 0640 || metadata.st_atim.tv_sec != 345678 || metadata.st_atim.tv_nsec != 456) return 217;
        if (metadata.st_mtim.tv_sec != 456789 || metadata.st_mtim.tv_nsec != 567) return 218;
        return 0;
    }
    int replace_open = argc >= 2 && strcmp(argv[1], "replace-open") == 0;
    int verify_replacement = argc >= 2 && strcmp(argv[1], "verify-replacement") == 0;
    if (replace_open || verify_replacement) {
        if (replace_open) {
            int displaced = open("/replacement", O_CREAT | O_EXCL | O_RDWR, 0644);
            if (displaced < 0) return 126;
            if (write(displaced, "OLD", 3) != 3 || fsync(displaced) != 0) return 127;
            struct stat old_metadata;
            if (fstat(displaced, &old_metadata) != 0 || old_metadata.st_nlink != 1) return 128;
            if (rename("/created-link", "/replacement") != 0) return 129;
            if (fstat(displaced, &old_metadata) != 0 || old_metadata.st_nlink != 0) return 130;
            if (pwrite(displaced, "GONE", 4, 0) != 4 || fsync(displaced) != 0) return 131;
            char old_bytes[4];
            if (pread(displaced, old_bytes, sizeof(old_bytes), 0) != (ssize_t)sizeof(old_bytes)
                || memcmp(old_bytes, "GONE", sizeof(old_bytes)) != 0) return 132;
            int named = open("/replacement", O_RDONLY);
            if (named < 0) return 133;
            struct stat named_metadata;
            if (fstat(named, &named_metadata) != 0 || named_metadata.st_ino == old_metadata.st_ino
                || named_metadata.st_nlink != 1 || named_metadata.st_size != 3) return 134;
            char named_bytes[3];
            if (pread(named, named_bytes, sizeof(named_bytes), 0) != (ssize_t)sizeof(named_bytes)
                || memcmp(named_bytes, "\0\0\0", sizeof(named_bytes)) != 0) return 135;
            return close(named) == 0 && close(displaced) == 0 ? 0 : 136;
        }
        struct stat missing;
        if (stat("/created-link", &missing) != -1 || errno != ENOENT) return 137;
        struct stat metadata;
        if (stat("/replacement", &metadata) != 0 || metadata.st_nlink != 1 || metadata.st_size != 3
            || (metadata.st_mode & 0777) != 0600 || metadata.st_mtim.tv_sec != 234567) return 138;
        int named = open("/replacement", O_RDONLY);
        if (named < 0) return 139;
        char named_bytes[3];
        if (pread(named, named_bytes, sizeof(named_bytes), 0) != (ssize_t)sizeof(named_bytes)
            || memcmp(named_bytes, "\0\0\0", sizeof(named_bytes)) != 0) return 140;
        return close(named) == 0 ? 0 : 141;
    }
    int create_tree = argc >= 2 && strcmp(argv[1], "create-tree") == 0;
    int verify_tree = argc >= 2 && strcmp(argv[1], "verify-tree") == 0;
    int verify_tree_moved = argc >= 2 && strcmp(argv[1], "verify-tree-moved") == 0;
    int verify_tree_removed = argc >= 2 && strcmp(argv[1], "verify-tree-removed") == 0;
    if (create_tree || verify_tree || verify_tree_moved || verify_tree_removed) {
        if (create_tree) {
            const struct timespec old_times[2] = {{1, 0}, {1, 0}};
            if (utimensat(AT_FDCWD, "/", old_times, 0) != 0) return 100;
            if (mkdir("/persist-tree", 0750) != 0) return 80;
            if (mkdir("/persist-tree/nested", 0700) != 0) return 81;
            if (utimensat(AT_FDCWD, "/persist-tree/nested", old_times, 0) != 0) return 101;
            int fd = open("/persist-tree/nested/file", O_CREAT | O_WRONLY, 0640);
            if (fd < 0) return 82;
            if (write(fd, "TREE", 4) != 4 || fsync(fd) != 0 || close(fd) != 0) return 83;
            return symlink("file", "/persist-tree/nested/link") == 0 ? 0 : 84;
        }
        if (verify_tree_removed) {
            struct stat missing;
            return lstat("/persist-moved", &missing) == -1 && errno == ENOENT ? 0 : 85;
        }
        const char *parent = verify_tree ? "/persist-tree" : "/persist-moved";
        const char *link_path = verify_tree ? "/persist-tree/nested/link" : "/persist-moved/nested/link";
        struct stat metadata;
        if (stat(parent, &metadata) != 0 || !S_ISDIR(metadata.st_mode) || metadata.st_nlink != 3) return 86;
        if (stat("/", &metadata) != 0 || metadata.st_mtim.tv_sec <= 1) return 102;
        if (stat(verify_tree ? "/persist-tree/nested" : "/persist-moved/nested", &metadata) != 0 || metadata.st_mtim.tv_sec <= 1) return 103;
        int fd = open(link_path, O_RDONLY);
        if (fd < 0) return 87;
        char bytes[4];
        if (read(fd, bytes, sizeof(bytes)) != 4 || memcmp(bytes, "TREE", 4) != 0 || close(fd) != 0) return 88;
        if (verify_tree) return rename(parent, "/persist-moved") == 0 ? 0 : 89;
        if (unlink("/persist-moved/nested/link") != 0) return 90;
        if (unlink("/persist-moved/nested/file") != 0) return 91;
        if (rmdir("/persist-moved/nested") != 0) return 92;
        return rmdir("/persist-moved") == 0 ? 0 : 93;
    }
    int create_symlink = argc >= 2 && strcmp(argv[1], "create-symlink") == 0;
    int verify_symlink = argc >= 2 && strcmp(argv[1], "verify-symlink") == 0;
    int verify_symlink_moved = argc >= 2 && strcmp(argv[1], "verify-symlink-moved") == 0;
    if (create_symlink || verify_symlink || verify_symlink_moved) {
        if (create_symlink) return symlink("/alias", "/state-link") == 0 ? 0 : 73;
        const char *path = verify_symlink_moved ? "/state-link-moved" : "/state-link";
        char target[32];
        if (readlink(path, target, sizeof(target)) != 6 || memcmp(target, "/alias", 6) != 0) return 74;
        struct stat metadata;
        if (lstat(path, &metadata) != 0 || !S_ISLNK(metadata.st_mode)) return 75;
        int fd = open(path, O_RDONLY);
        if (fd < 0) return 76;
        if (close(fd) != 0) return 77;
        if (verify_symlink) return rename(path, "/state-link-moved") == 0 ? 0 : 78;
        return unlink(path) == 0 ? 0 : 79;
    }
    int create_file = argc >= 2 && strcmp(argv[1], "create-file") == 0;
    int verify_created = argc >= 2 && strcmp(argv[1], "verify-created") == 0;
    int verify_created_shrunk = argc >= 2 && strcmp(argv[1], "verify-created-shrunk") == 0;
    int verify_created_link = argc >= 2 && strcmp(argv[1], "verify-created-link") == 0;
    if (create_file || verify_created || verify_created_shrunk || verify_created_link) {
        off_t offset = 8LL * 1024 * 1024 * 1024 + 7;
        if (create_file) {
            int fd = open("/created", O_CREAT | O_EXCL | O_RDWR, 0640);
            if (fd < 0) return 53;
            if (pwrite(fd, "NEWW", 4, offset) != 4) return 54;
            if (fsync(fd) != 0) return 55;
            return close(fd) == 0 ? 0 : 56;
        }
        const char *path = verify_created_link ? "/created-link" : "/created";
        int fd = open(path, verify_created ? O_RDWR | O_APPEND : O_RDONLY);
        if (fd < 0) return 57;
        struct stat metadata;
        if (fstat(fd, &metadata) != 0) return 58;
        if (verify_created) {
            if (metadata.st_size != offset + 4) return 59;
            if (write(fd, "!", 1) != 1) return 60;
            if (fstat(fd, &metadata) != 0 || metadata.st_size != offset + 5) return 61;
            unsigned char bytes[5];
            if (pread(fd, bytes, sizeof(bytes), offset) != (ssize_t)sizeof(bytes)) return 62;
            if (memcmp(bytes, "NEWW!", sizeof(bytes)) != 0) return 63;
            if (ftruncate(fd, 3) != 0 || fsync(fd) != 0) return 64;
        } else {
            if (metadata.st_size != 3) return 65;
            unsigned char bytes[3];
            if (pread(fd, bytes, sizeof(bytes), 0) != (ssize_t)sizeof(bytes)) return 66;
            if (memcmp(bytes, "\0\0\0", sizeof(bytes)) != 0) return 67;
            if (verify_created_shrunk) {
                if (link("/created", "/created-link") != 0) return 68;
                if (rename("/created", "/created-moved") != 0) return 69;
                if (unlink("/created-moved") != 0) return 70;
            } else if (metadata.st_nlink != 1) {
                return 71;
            }
        }
        return close(fd) == 0 ? 0 : 72;
    }
    int rename_state = argc >= 2 && strcmp(argv[1], "rename-state") == 0;
    int verify_rename = argc >= 2 && strcmp(argv[1], "verify-rename") == 0;
    int unlink_state = argc >= 2 && strcmp(argv[1], "unlink-state") == 0;
    int verify_unlink = argc >= 2 && strcmp(argv[1], "verify-unlink") == 0;
    if (rename_state || verify_rename || unlink_state || verify_unlink) {
        if (rename_state) {
            if (link("/state", "/alias") != 0) return 45;
            if (rename("/state", "/moved") != 0) return 32;
        }
        if (verify_unlink) {
            if (open("/state", O_RDONLY) >= 0 || errno != ENOENT) return 33;
            if (open("/moved", O_RDONLY) >= 0 || errno != ENOENT) return 34;
            int alias = open("/alias", O_RDONLY);
            if (alias < 0) return 46;
            struct stat alias_metadata;
            if (fstat(alias, &alias_metadata) != 0 || alias_metadata.st_nlink != 1) return 47;
            return close(alias) == 0 ? 0 : 48;
        }
        if (open("/state", O_RDONLY) >= 0 || errno != ENOENT) return 35;
        int fd = open("/moved", O_RDONLY);
        if (fd < 0) return 36;
        off_t offset = 8LL * 1024 * 1024 * 1024 + 7;
        struct stat metadata;
        if (fstat(fd, &metadata) != 0 || metadata.st_size != offset + 4) return 37;
        int alias = open("/alias", O_RDONLY);
        if (alias < 0) return 49;
        struct stat alias_metadata;
        if (fstat(alias, &alias_metadata) != 0 || alias_metadata.st_ino != metadata.st_ino || alias_metadata.st_nlink != 2) return 50;
        if (close(alias) != 0) return 51;
        unsigned char bytes[4];
        if (pread(fd, bytes, sizeof(bytes), offset) != (ssize_t)sizeof(bytes)) return 38;
        if (memcmp(bytes, "\0\0\0\0", sizeof(bytes)) != 0) return 39;
        if (unlink_state) {
            if (unlink("/moved") != 0) return 40;
            if (open("/moved", O_RDONLY) >= 0 || errno != ENOENT) return 41;
            if (fstat(fd, &metadata) != 0 || metadata.st_nlink != 1) return 52;
            if (pread(fd, bytes, sizeof(bytes), offset) != (ssize_t)sizeof(bytes)) return 42;
            if (memcmp(bytes, "\0\0\0\0", sizeof(bytes)) != 0) return 43;
        }
        return close(fd) == 0 ? 0 : 44;
    }
    int resize = argc >= 2 && strcmp(argv[1], "resize") == 0;
    int verify_resize = argc >= 2 && strcmp(argv[1], "verify-resize") == 0;
    int verify_zero = argc >= 2 && strcmp(argv[1], "verify-zero") == 0;
    if (resize || verify_resize || verify_zero) {
        int fd = open("/state", O_RDWR | (resize ? O_TRUNC : 0));
        if (fd < 0) return 19;
        off_t offset = 8LL * 1024 * 1024 * 1024 + 7;
        if (resize) {
            struct stat metadata;
            if (fstat(fd, &metadata) != 0 || metadata.st_size != 0) return 20;
            if (pwrite(fd, "GROW", 4, offset) != 4) return 21;
        } else {
            struct stat metadata;
            if (fstat(fd, &metadata) != 0 || metadata.st_size != offset + 4) return 22;
            unsigned char prefix[8];
            if (pread(fd, prefix, sizeof(prefix), 0) != (ssize_t)sizeof(prefix)) return 30;
            if (memcmp(prefix, "\0\0\0\0\0\0\0\0", sizeof(prefix)) != 0) return 31;
            unsigned char bytes[4];
            if (pread(fd, bytes, sizeof(bytes), offset) != (ssize_t)sizeof(bytes)) return 23;
            if (verify_resize && memcmp(bytes, "GROW", 4) != 0) return 24;
            if (verify_zero && memcmp(bytes, "\0\0\0\0", 4) != 0) return 25;
            if (verify_resize) {
                if (ftruncate(fd, 2) != 0) return 26;
                if (ftruncate(fd, offset + 4) != 0) return 27;
            }
        }
        if (fsync(fd) != 0) return 28;
        return close(fd) == 0 ? 0 : 29;
    }
    int orphan_many = argc >= 2 && strcmp(argv[1], "orphan-many") == 0;
    int open_orphan_many = argc >= 2 && strcmp(argv[1], "open-orphan-many") == 0;
    int verify_orphan_many = argc >= 2 && strcmp(argv[1], "verify-orphan-many") == 0;
    int orphan = -1;
    if (orphan_many || open_orphan_many) {
        orphan = open("/orphan", O_CREAT | O_EXCL | O_RDWR, 0640);
        if (orphan < 0) return 104;
        if ((open_orphan_many
                ? pwrite(orphan, "HELD", 4, 0) != 4
                : pwrite(orphan, large_write, 4096, 0) != 4096)
            || fsync(orphan) != 0) return 105;
        if (unlink("/orphan") != 0) return 106;
        struct stat orphan_metadata;
        if (fstat(orphan, &orphan_metadata) != 0 || orphan_metadata.st_nlink != 0) return 117;
        if (orphan_many && close(orphan) != 0) return 118;
    }
    if (verify_orphan_many) {
        struct stat missing;
        if (stat("/orphan", &missing) != -1 || errno != ENOENT) return 107;
    }
    int verify_many = argc >= 2 && (strcmp(argv[1], "verify-many") == 0 || verify_orphan_many);
    int write_many = argc >= 2 && (strcmp(argv[1], "many") == 0 || orphan_many || open_orphan_many);
    if (verify_many || write_many) {
        int large_fd = open("/large", O_RDWR);
        if (large_fd < 0) return 12;
        struct stat metadata;
        if (fstat(large_fd, &metadata) != 0 || metadata.st_size < 32 * 1024 * 1024) return 13;
        for (int chunk = 0; chunk < 16; chunk++) {
            for (size_t index = 0; index < sizeof(large_write); index++) {
                large_write[index] = (unsigned char)((index / 4096) ^ index ^ chunk ^ 0x5a);
            }
            off_t offset = (off_t)chunk * (off_t)sizeof(large_write);
            if (verify_many) {
                for (size_t index = 0; index < sizeof(large_write); index += sizeof(verify_buffer)) {
                    if (pread(large_fd, verify_buffer, sizeof(verify_buffer), offset + (off_t)index) != (ssize_t)sizeof(verify_buffer)) return 14;
                    if (memcmp(verify_buffer, large_write + index, sizeof(verify_buffer)) != 0) return 15;
                }
            } else if (pwrite(large_fd, large_write, sizeof(large_write), offset) != (ssize_t)sizeof(large_write)) {
                return 16;
            }
        }
        if (!verify_many && fsync(large_fd) != 0) return 17;
        if (open_orphan_many) {
            int released = 0;
            for (int attempt = 0; attempt < 600; attempt++) {
                int marker = open("/release", O_RDONLY);
                if (marker >= 0) {
                    if (close(marker) != 0) return 119;
                    released = 1;
                    break;
                }
                if (errno != ENOENT) return 120;
                const struct timespec pause = {0, 100 * 1000 * 1000};
                if (nanosleep(&pause, NULL) != 0) return 121;
            }
            if (!released) return 122;
            char held[4];
            struct stat orphan_metadata;
            if (pread(orphan, held, sizeof(held), 0) != (ssize_t)sizeof(held) || memcmp(held, "HELD", sizeof(held)) != 0) return 123;
            if (fstat(orphan, &orphan_metadata) != 0 || orphan_metadata.st_nlink != 0) return 124;
            if (close(orphan) != 0 || unlink("/release") != 0) return 125;
        }
        return close(large_fd) == 0 ? 0 : 18;
    }
    int verify_tail = argc >= 2 && strcmp(argv[1], "verify-large-tail") == 0;
    int write_tail = argc >= 2 && strcmp(argv[1], "large-tail") == 0;
    int near_dense = argc >= 2 && strcmp(argv[1], "near-dense") == 0;
    int verify_near_dense = argc >= 2 && strcmp(argv[1], "verify-near-dense") == 0;
    if (verify_tail || write_tail || near_dense || verify_near_dense || (argc >= 2 && strcmp(argv[1], "large") == 0)) {
        int large_fd = open("/large", O_RDWR);
        if (large_fd < 0) return 5;
        struct statvfs before;
        if ((near_dense || verify_near_dense) && statvfs("/", &before) != 0) return 12;
        off_t offset = 13;
        if (verify_tail || write_tail) {
            struct stat metadata;
            if (fstat(large_fd, &metadata) != 0 || metadata.st_size < (off_t)sizeof(large_write) + 13) return 9;
            offset = metadata.st_size - (off_t)sizeof(large_write) - 13;
        }
        for (size_t index = 0; index < sizeof(large_write); index++) {
            large_write[index] = (unsigned char)((index / 4096) ^ index);
        }
        if (verify_tail || verify_near_dense) {
            for (size_t index = 0; index < sizeof(large_write); index += sizeof(verify_buffer)) {
                if (pread(large_fd, verify_buffer, sizeof(verify_buffer), offset + (off_t)index) != (ssize_t)sizeof(verify_buffer)) return 10;
                if (memcmp(verify_buffer, large_write + index, sizeof(verify_buffer)) != 0) return 11;
            }
        } else {
            if (pwrite(large_fd, large_write, sizeof(large_write), offset) != (ssize_t)sizeof(large_write)) return 6;
            if (fsync(large_fd) != 0) return 7;
        }
        if (near_dense || verify_near_dense) {
            struct statvfs after;
            if (statvfs("/", &after) != 0 || after.f_blocks != before.f_blocks) return 13;
            if (near_dense && (before.f_bfree == 0 || after.f_bfree != before.f_bfree - 1)) return 14;
            if (verify_near_dense && after.f_bfree != before.f_bfree) return 15;
            puts("NEAR_DENSE_LEDGER_OK");
        }
        return close(large_fd) == 0 ? 0 : 8;
    }
    int fd = open("/state", O_RDWR);
    if (fd < 0) return 1;
    if (pwrite(fd, "XY", 2, 0) != 2) return 2;
    if ((argc < 2 || argv[1][0] != 'u') && fsync(fd) != 0) return 3;
    return close(fd) == 0 ? 0 : 4;
}
