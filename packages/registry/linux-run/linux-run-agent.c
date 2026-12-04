// SPDX-License-Identifier: GPL-2.0-or-later
#define _GNU_SOURCE
#include "linux-run-agent.h"
#include "linux-run-protocol.h"

#include <arpa/inet.h>
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <poll.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/file.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/statvfs.h>
#include <unistd.h>

struct request {
	const uint8_t *bytes;
	size_t left;
	int invalid;
};

struct handle {
	uint32_t id;
	int fd;
	DIR *directory;
	int socket;
};

static struct handle handles[256];
static uint32_t next_handle = 1;
static int disk_directory = -1;
static int disk_lock = -1;
static uint32_t disk_handle;
static int disk_unpublished;
static const char disk_image[] = "disk.img";
static const char staging_image[] = ".disk.img.new";

static uint32_t get_u32(const uint8_t *p)
{
	return (uint32_t)p[0] | (uint32_t)p[1] << 8 | (uint32_t)p[2] << 16 | (uint32_t)p[3] << 24;
}

static void put_u32(uint8_t *p, uint32_t v)
{
	for (size_t i = 0; i < 4; i++)
		p[i] = (uint8_t)(v >> (8 * i));
}

static void put_u64(uint8_t *p, uint64_t v)
{
	put_u32(p, (uint32_t)v);
	put_u32(p + 4, (uint32_t)(v >> 32));
}

static uint32_t read_u32(struct request *req)
{
	if (req->left < 4) {
		req->invalid = 1;
		return 0;
	}
	uint32_t result = get_u32(req->bytes);
	req->bytes += 4;
	req->left -= 4;
	return result;
}

static uint64_t read_u64(struct request *req)
{
	uint64_t lo = read_u32(req);
	uint64_t hi = read_u32(req);
	return lo | hi << 32;
}

static void read_string(struct request *req, char out[PATH_MAX])
{
	uint32_t n = read_u32(req);
	if (!n || n >= PATH_MAX || n > req->left || memchr(req->bytes, '\0', n)) {
		req->invalid = 1;
		out[0] = '\0';
		return;
	}
	memcpy(out, req->bytes, n);
	out[n] = '\0';
	req->bytes += n;
	req->left -= n;
}

static int request_complete(const struct request *req)
{
	if (req->invalid || req->left) {
		errno = EINVAL;
		return 0;
	}
	return 1;
}

static struct handle *find_handle(uint32_t id)
{
	for (size_t i = 0; i < sizeof handles / sizeof handles[0]; i++)
		if (id && handles[i].id == id)
			return &handles[i];
	errno = EBADF;
	return NULL;
}

static int store_handle(int fd, DIR *directory, int socket, uint8_t *out)
{
	for (size_t i = 0; i < sizeof handles / sizeof handles[0]; i++) {
		if (!handles[i].id && next_handle != 0) {
			handles[i] = (struct handle){ .id = next_handle++, .fd = fd, .directory = directory, .socket = socket };
			put_u32(out, handles[i].id);
			return 4;
		}
	}
	if (directory)
		closedir(directory);
	else
		close(fd);
	errno = EMFILE;
	return -1;
}

static int supported_mode(mode_t mode)
{
	return S_ISREG(mode) || S_ISDIR(mode) || S_ISLNK(mode);
}

static int pack_stat(uint8_t *out, const struct stat *info)
{
	if (!supported_mode(info->st_mode)) {
		errno = EOPNOTSUPP;
		return -1;
	}
	put_u32(out, info->st_mode);
	put_u32(out + 4, info->st_uid);
	put_u32(out + 8, info->st_gid);
	put_u32(out + 12, info->st_nlink);
	put_u64(out + 16, info->st_size);
	put_u64(out + 24, info->st_ino);
	put_u64(out + 32, info->st_dev);
	put_u64(out + 40, (int64_t)info->st_atim.tv_sec * 1000 + info->st_atim.tv_nsec / 1000000);
	put_u64(out + 48, (int64_t)info->st_mtim.tv_sec * 1000 + info->st_mtim.tv_nsec / 1000000);
	put_u64(out + 56, (int64_t)info->st_ctim.tv_sec * 1000 + info->st_ctim.tv_nsec / 1000000);
	return 64;
}

static int filesystem_stats(const char *path, uint8_t *out)
{
	struct statvfs info;
	if (statvfs(path, &info) < 0)
		return -1;
	put_u32(out, info.f_frsize);
	put_u64(out + 4, info.f_blocks);
	put_u64(out + 12, info.f_bfree);
	put_u64(out + 20, info.f_bavail);
	put_u64(out + 28, info.f_files);
	put_u64(out + 36, info.f_ffree);
	put_u32(out + 44, info.f_namemax);
	return 48;
}

static int new_file(struct request *req, const char *path, uint8_t *out, int create)
{
	uint32_t flags = read_u32(req);
	mode_t mode = 0;
	int local_flags = O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC;
	if (create) {
		mode = flags & 0777;
		local_flags |= O_RDWR | O_CREAT | O_EXCL;
	} else {
		if (flags & LRA_OPEN_WRITE)
			local_flags |= flags & LRA_OPEN_READ ? O_RDWR : O_WRONLY;
		else
			local_flags |= O_RDONLY;
		if (flags & LRA_OPEN_TRUNCATE)
			local_flags |= O_TRUNC;
		if (flags & LRA_OPEN_APPEND)
			local_flags |= O_APPEND;
	}
	if (!request_complete(req))
		return -1;
	if (!create) {
		struct stat info;
		if (lstat(path, &info) < 0)
			return -1;
		if (!S_ISREG(info.st_mode)) {
			errno = S_ISDIR(info.st_mode) ? EISDIR : EOPNOTSUPP;
			return -1;
		}
	}
	int fd = open(path, local_flags, mode);
	if (fd < 0)
		return -1;
	struct stat info;
	if (fstat(fd, &info) < 0 || !S_ISREG(info.st_mode)) {
		int error = errno ? errno : EOPNOTSUPP;
		close(fd);
		errno = error;
		return -1;
	}
	return store_handle(fd, NULL, 0, out);
}

static int list_entry(DIR *directory, uint8_t *out)
{
	struct dirent *entry;
	struct stat info;
	for (;;) {
		errno = 0;
		entry = readdir(directory);
		if (!entry)
			return errno ? -1 : 0;
		if (!strcmp(entry->d_name, ".") || !strcmp(entry->d_name, ".."))
			continue;
		if (fstatat(dirfd(directory), entry->d_name, &info, AT_SYMLINK_NOFOLLOW) < 0) {
			if (errno == ENOENT)
				continue;
			return -1;
		}
		if (supported_mode(info.st_mode))
			break;
	}
	size_t length = strlen(entry->d_name);
	put_u32(out, info.st_mode);
	put_u64(out + 4, info.st_ino);
	put_u64(out + 12, info.st_dev);
	memcpy(out + 20, entry->d_name, length);
	return (int)(20 + length);
}

static struct timespec milliseconds(int64_t ms)
{
	struct timespec result = {.tv_sec = ms / 1000, .tv_nsec = ms % 1000 * 1000000};
	if (result.tv_nsec < 0) {
		result.tv_sec--;
		result.tv_nsec += 1000000000;
	}
	return result;
}

static int set_attributes(struct request *req, const char *path, int fd)
{
	uint32_t mask = read_u32(req);
	mode_t mode = read_u32(req) & 0777;
	uid_t uid = read_u32(req);
	gid_t gid = read_u32(req);
	uint64_t size = read_u64(req);
	int64_t atime = (int64_t)read_u64(req);
	int64_t mtime = (int64_t)read_u64(req);
	if (!request_complete(req))
		return -1;
	if ((mask & LRA_ATTR_SIZE) && size > INT64_MAX) {
		errno = EINVAL;
		return -1;
	}
	if (mask & (LRA_ATTR_UID | LRA_ATTR_GID)) {
		if (!(mask & LRA_ATTR_UID)) uid = (uid_t)-1;
		if (!(mask & LRA_ATTR_GID)) gid = (gid_t)-1;
		if ((path ? lchown(path, uid, gid) : fchown(fd, uid, gid)) < 0)
			return -1;
	}
	if (mask & LRA_ATTR_MODE)
		if ((path ? fchmodat(AT_FDCWD, path, mode, AT_SYMLINK_NOFOLLOW) : fchmod(fd, mode)) < 0)
			return -1;
	if (mask & LRA_ATTR_SIZE)
		if ((path ? truncate(path, (off_t)size) : ftruncate(fd, (off_t)size)) < 0)
			return -1;
	if (mask & (LRA_ATTR_ATIME | LRA_ATTR_MTIME)) {
		const struct timespec omit = {.tv_nsec = UTIME_OMIT};
		struct timespec times[2] = {
			mask & LRA_ATTR_ATIME ? milliseconds(atime) : omit,
			mask & LRA_ATTR_MTIME ? milliseconds(mtime) : omit,
		};
		if ((path ? utimensat(AT_FDCWD, path, times, AT_SYMLINK_NOFOLLOW) : futimens(fd, times)) < 0)
			return -1;
	}
	return 0;
}

static int file_request(int op, struct request *req, uint8_t *out)
{
	uint32_t id = read_u32(req);
	struct handle *handle = find_handle(id);
	if (!handle)
		return -1;
	if (op == LRA_CLOSE) {
		if (!request_complete(req))
			return -1;
		handle->id = 0;
		int result = handle->directory ? closedir(handle->directory) : close(handle->fd);
		if (id == disk_handle) {
			int error = errno;
			close(disk_lock);
			close(disk_directory);
			disk_lock = disk_directory = -1;
			disk_handle = 0;
			disk_unpublished = 0;
			errno = error;
		}
		return result;
	}
	if (op == LRA_DIR_NEXT) {
		if (!request_complete(req))
			return -1;
		if (!handle->directory) {
			errno = ENOTDIR;
			return -1;
		}
		size_t offset = 0;
		// Leave space for a full entry before advancing the directory.
		while (offset + 24 + NAME_MAX <= LR_MAX_DATA_BYTES - 4) {
			int n = list_entry(handle->directory, out + offset + 4);
			if (n <= 0)
				return n < 0 ? -1 : (int)offset;
			put_u32(out + offset, (uint32_t)n);
			offset += 4 + (size_t)n;
		}
		return (int)offset;
	}
	if (handle->directory) {
		errno = EISDIR;
		return -1;
	}
	if (op == LRA_FSETATTR)
		return set_attributes(req, NULL, handle->fd);
	if (op == LRA_READ || op == LRA_WRITE) {
		uint64_t offset = read_u64(req);
		uint32_t length = read_u32(req);
		if (req->invalid || offset > INT64_MAX || length > LR_MAX_DATA_BYTES - 20 ||
		    req->left != (op == LRA_WRITE ? length : 0)) {
			errno = EINVAL;
			return -1;
		}
		if (op == LRA_READ)
			return (int)pread(handle->fd, out, length, (off_t)offset);
		ssize_t wrote = pwrite(handle->fd, req->bytes, length, (off_t)offset);
		if (wrote < 0)
			return -1;
		put_u32(out, (uint32_t)wrote);
		return 4;
	}
	if (!request_complete(req))
		return -1;
	if (op == LRA_FSYNC)
		return fsync(handle->fd);
	struct stat info;
	return fstat(handle->fd, &info) < 0 ? -1 : pack_stat(out, &info);
}

static int path_request(int op, struct request *req, uint8_t *out)
{
	char path[PATH_MAX];
	read_string(req, path);
	if (req->invalid || path[0] != '/') {
		errno = EINVAL;
		return -1;
	}
	if (op == LRA_OPEN || op == LRA_CREATE)
		return new_file(req, path, out, op == LRA_CREATE);
	if (op == LRA_SETATTR)
		return set_attributes(req, path, -1);
	if (op == LRA_RENAME || op == LRA_SYMLINK || op == LRA_LINK) {
		char target[PATH_MAX];
		read_string(req, target);
		if (!request_complete(req))
			return -1;
		if (op == LRA_SYMLINK)
			return symlink(target, path);
		if (target[0] != '/') {
			errno = EINVAL;
			return -1;
		}
		return op == LRA_RENAME ? rename(path, target) : link(path, target);
	}
	if (op == LRA_MKDIR || op == LRA_REMOVE) {
		uint32_t arg = read_u32(req);
		if (!request_complete(req))
			return -1;
		if (op == LRA_MKDIR)
			return mkdir(path, arg & 0777);
		return arg ? rmdir(path) : unlink(path);
	}
	if (!request_complete(req))
		return -1;
	switch (op) {
	case LRA_STAT: {
		struct stat info;
		return lstat(path, &info) < 0 ? -1 : pack_stat(out, &info);
	}
	case LRA_DIR_OPEN: {
		DIR *directory = opendir(path);
		return directory ? store_handle(-1, directory, 0, out) : -1;
	}
	case LRA_READLINK:
		return (int)readlink(path, (char *)out, LR_MAX_DATA_BYTES - 4);
	case LRA_STATFS:
		return filesystem_stats(path, out);
	default:
		errno = EINVAL;
		return -1;
	}
}

/* Network requests always operate on a nonblocking socket. The host polls
 * through the normal agent protocol without holding up filesystem calls. */
static int network_open(struct request *req, uint8_t *out)
{
	uint32_t port = read_u32(req);
	if (req->invalid || req->left != 4 || port != 7023 ||
	    memcmp(req->bytes, (uint8_t[]){192, 0, 2, 1}, 4)) {
		errno = EINVAL;
		return -1;
	}
	struct sockaddr_in destination = {
		.sin_family = AF_INET,
		.sin_port = htons((uint16_t)port),
	};
	memcpy(&destination.sin_addr, req->bytes, sizeof destination.sin_addr);
	int fd = socket(AF_INET, SOCK_STREAM | SOCK_CLOEXEC | SOCK_NONBLOCK, 0);
	if (fd < 0)
		return -1;
	if (connect(fd, (struct sockaddr *)&destination, sizeof destination) < 0 &&
	    errno != EINPROGRESS) {
		int error = errno;
		close(fd);
		errno = error;
		return -1;
	}
	return store_handle(fd, NULL, 1, out);
}

static int network_io(int op, struct request *req, uint8_t *out)
{
	struct handle *handle = find_handle(read_u32(req));
	if (!handle || !handle->socket) {
		errno = EBADF;
		return -1;
	}
	int fd = handle->fd;
	if (op == LRA_NET_WRITE) {
		if (!req->left || req->invalid) {
			errno = EINVAL;
			return -1;
		}
		ssize_t written = send(fd, req->bytes, req->left, MSG_NOSIGNAL);
		if (written < 0)
			return -1;
		put_u32(out, (uint32_t)written);
		return 4;
	}
	if (op == LRA_NET_READ) {
		uint32_t limit = read_u32(req);
		if (!request_complete(req))
			return -1;
		if (limit == 0 || limit > LR_MAX_DATA_BYTES - 4) {
			errno = EINVAL;
			return -1;
		}
		return (int)recv(fd, out, limit, 0);
	}
	if (!request_complete(req))
		return -1;
	if (op == LRA_NET_SHUTDOWN)
		return shutdown(fd, SHUT_WR);
	struct pollfd probe = { .fd = fd, .events = POLLOUT };
	int ready = poll(&probe, 1, 0);
	if (ready < 0)
		return -1;
	if (ready == 0) {
		errno = EAGAIN;
		return -1;
	}
	int error;
	socklen_t length = sizeof error;
	if (getsockopt(fd, SOL_SOCKET, SO_ERROR, &error, &length) < 0)
		return -1;
	if (error) {
		errno = error;
		return -1;
	}
	return 0;
}

static int open_disk_directory(const char *home, const char *distro)
{
	const char *parents[] = {".local", "share", "linux-run", distro};
	int fd = open(home, O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC);
	if (fd < 0)
		return -1;
	for (size_t i = 0; i < sizeof parents / sizeof parents[0]; i++) {
		if (mkdirat(fd, parents[i], 0700) < 0 && errno != EEXIST)
			break;
		int next = openat(fd, parents[i], O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC);
		if (next < 0)
			break;
		close(fd);
		fd = next;
		if (i + 1 == sizeof parents / sizeof parents[0])
			return fd;
	}
	int error = errno;
	close(fd);
	errno = error;
	return -1;
}

static int private_file_at(int dir, const char *name, int flags)
{
	int fd = openat(dir, name, O_RDWR | O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC | flags, 0600);
	if (fd < 0)
		return -1;
	struct stat info;
	int error = 0;
	if (fstat(fd, &info) < 0)
		error = errno;
	else if (!S_ISREG(info.st_mode) || info.st_uid != geteuid() ||
	    (info.st_mode & 077) || info.st_nlink != 1)
		error = EACCES;
	if (error) {
		close(fd);
		errno = error;
		return -1;
	}
	return fd;
}

static int open_disk(struct request *req, const char *home, const char *distro, uint8_t *out)
{
	if (!request_complete(req))
		return -1;
	if (disk_lock >= 0) {
		errno = EBUSY;
		return -1;
	}
	int dir = open_disk_directory(home, distro);
	if (dir < 0)
		return -1;
	int lock = private_file_at(dir, ".disk.lock", O_CREAT);
	int fd = -1;
	if (lock < 0 || flock(lock, LOCK_EX | LOCK_NB) < 0)
		goto fail;
	fd = private_file_at(dir, disk_image, 0);
	int fresh = fd < 0 && errno == ENOENT;
	if (fresh) {
		// A prior interrupted initialization only leaves a staging file.
		fd = private_file_at(dir, staging_image, O_CREAT);
		if (fd >= 0 && ftruncate(fd, 0) < 0)
			goto fail;
	}
	if (fd < 0)
		goto fail;
	int result = store_handle(fd, NULL, 0, out);
	if (result < 0) {
		fd = -1; // store_handle closed it.
		goto fail;
	}
	disk_directory = dir;
	disk_lock = lock;
	disk_handle = get_u32(out);
	disk_unpublished = fresh;
	out[4] = (uint8_t)fresh;
	return 5;

fail: {
	int error = errno;
	if (fd >= 0) close(fd);
	if (lock >= 0) close(lock);
	close(dir);
	errno = error;
	return -1;
}
}

static int publish_disk(struct request *req)
{
	if (!request_complete(req))
		return -1;
	if (!disk_unpublished) {
		errno = EINVAL;
		return -1;
	}
	struct handle *file = find_handle(disk_handle);
	if (!file || fsync(file->fd) < 0 ||
	    renameat(disk_directory, staging_image, disk_directory, disk_image) < 0)
		return -1;
	disk_unpublished = 0;
	return fsync(disk_directory);
}

static int agent_request(const uint8_t *in, size_t length, uint8_t *out,
    const char *home, const char *distro)
{
	if (!length) {
		errno = EINVAL;
		return -1;
	}
	int op = in[0];
	struct request req = {.bytes = in + 1, .left = length - 1};
	switch (op) {
	case LRA_DISK_OPEN:
		return open_disk(&req, home, distro, out);
	case LRA_DISK_PUBLISH:
		return publish_disk(&req);
	case LRA_NET_OPEN:
		return network_open(&req, out);
	case LRA_NET_CONNECTED: case LRA_NET_WRITE: case LRA_NET_READ: case LRA_NET_SHUTDOWN:
		return network_io(op, &req, out);
	case LRA_READ: case LRA_WRITE: case LRA_CLOSE: case LRA_DIR_NEXT:
	case LRA_FSTAT: case LRA_FSETATTR: case LRA_FSYNC:
		return file_request(op, &req, out);
	default:
		return path_request(op, &req, out);
	}
}

static int transfer(int fd, uint8_t *bytes, size_t count, int sending)
{
	while (count) {
		ssize_t n = sending ? write(fd, bytes, count) : read(fd, bytes, count);
		if (n < 0 && errno == EINTR)
			continue;
		if (n <= 0)
			return -1;
		bytes += n;
		count -= (size_t)n;
	}
	return 0;
}

int run_linux_file_agent(int socket_fd, const char *home, const char *distro)
{
	static uint8_t in[LR_MAX_DATA_BYTES];
	static uint8_t out[LR_HEADER_BYTES + LR_MAX_DATA_BYTES];
	for (;;) {
		uint8_t header[LR_HEADER_BYTES];
		if (transfer(socket_fd, header, sizeof header, 0) < 0)
			return 0;
		uint32_t size = get_u32(header + 2);
		if (header[0] != LR_AGENT_REQUEST || header[1] || size > sizeof in)
			return 1;
		if (transfer(socket_fd, in, size, 0) < 0)
			return 1;
		errno = 0;
		int result = agent_request(in, size, out + LR_HEADER_BYTES + 4, home, distro);
		out[0] = LR_AGENT_REPLY;
		put_u32(out + 2, result < 0 ? 4 : (uint32_t)result + 4);
		put_u32(out + LR_HEADER_BYTES, result < 0 ? errno ? errno : EIO : 0);
		if (transfer(socket_fd, out,
		    LR_HEADER_BYTES + 4 + (result < 0 ? 0 : (size_t)result), 1) < 0)
			return 0;
	}
}
