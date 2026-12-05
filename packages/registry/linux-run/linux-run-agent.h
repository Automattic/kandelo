// SPDX-License-Identifier: GPL-2.0-or-later
#ifndef KANDELO_LINUX_RUN_AGENT_H
#define KANDELO_LINUX_RUN_AGENT_H

#define LRA_STAT 1
#define LRA_OPEN 2
#define LRA_CREATE 3
#define LRA_READ 4
#define LRA_WRITE 5
#define LRA_CLOSE 6
#define LRA_DIR_OPEN 7
#define LRA_DIR_NEXT 8
#define LRA_READLINK 9
#define LRA_MKDIR 10
#define LRA_REMOVE 11
#define LRA_RENAME 12
#define LRA_SYMLINK 13
#define LRA_LINK 14
#define LRA_SETATTR 15
#define LRA_FSTAT 16
#define LRA_FSETATTR 17
#define LRA_FSYNC 18
#define LRA_STATFS 19
#define LRA_NET_OPEN 20
#define LRA_NET_CONNECTED 21
#define LRA_NET_WRITE 22
#define LRA_NET_READ 23
#define LRA_NET_SHUTDOWN 24
#define LRA_DISK_OPEN 25
#define LRA_DISK_PUBLISH 26

#define LRA_OPEN_READ 1
#define LRA_OPEN_WRITE 2
#define LRA_OPEN_TRUNCATE 4
#define LRA_OPEN_APPEND 8

#define LRA_ATTR_MODE 1
#define LRA_ATTR_UID 2
#define LRA_ATTR_GID 4
#define LRA_ATTR_SIZE 8
#define LRA_ATTR_ATIME 16
#define LRA_ATTR_MTIME 32

int run_linux_file_agent(int socket_fd, const char *home, const char *distro);

#endif
