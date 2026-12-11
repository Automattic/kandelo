// SPDX-License-Identifier: GPL-2.0-or-later
#define _GNU_SOURCE
#include "linux-run-state.h"

#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <pwd.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/file.h>
#include <sys/stat.h>
#include <unistd.h>

static char *join_path(const char *directory, const char *member)
{
	char *result;
	return asprintf(&result, "%s/%s", directory, member) < 0 ? NULL : result;
}

static char *state_directory(const char *home, const char *name, const char *fallback)
{
	const char *base = getenv(name);
	if (base && *base == '/')
		return join_path(base, "linux-run");
	char *result;
	return asprintf(&result, "%s/%s/linux-run", home, fallback) < 0 ? NULL : result;
}

int valid_distro_name(const char *name)
{
	size_t n = strlen(name);
	if (!n || n > LR_DISTRO_NAME_BYTES || name[0] == '-')
		return 0;
	for (const char *p = name; *p; p++)
		if (!(*p >= 'a' && *p <= 'z') && !(*p >= '0' && *p <= '9') && *p != '-')
			return 0;
	return 1;
}

static int ensure_directory(const char *path)
{
	char *prefix = strdup(path);
	if (!prefix)
		return -1;
	for (char *end = prefix + 1;; end++) {
		if (*end != '/' && *end != '\0')
			continue;
		char previous = *end;
		*end = '\0';
		if (mkdir(prefix, 0700) < 0) {
			struct stat info;
			if (errno != EEXIST || stat(prefix, &info) < 0) {
				free(prefix);
				return -1;
			}
			if (!S_ISDIR(info.st_mode)) {
				free(prefix);
				errno = ENOTDIR;
				return -1;
			}
		}
		*end = previous;
		if (!previous)
			break;
	}
	free(prefix);
	return 0;
}

int load_user_state(struct user_state *state)
{
	struct passwd *account = getpwuid(geteuid());
	if (!account || !account->pw_dir || account->pw_dir[0] != '/') {
		errno = ENOENT;
		return -1;
	}
	state->config = state_directory(account->pw_dir, "XDG_CONFIG_HOME", ".config");
	state->data = state_directory(account->pw_dir, "XDG_DATA_HOME", ".local/share");
	state->cache = state_directory(account->pw_dir, "XDG_CACHE_HOME", ".cache");
	state->consent = -1;
	if (!state->config || !state->data || !state->cache)
		return -1;
	char *path = join_path(state->config, "config");
	if (!path)
		return -1;
	FILE *file = fopen(path, "r");
	free(path);
	if (!file)
		return errno == ENOENT ? 0 : -1;

	char *line = NULL;
	size_t capacity = 0;
	ssize_t length;
	while ((length = getline(&line, &capacity, file)) >= 0) {
		if (length && line[length - 1] == '\n')
			line[length - 1] = '\0';
		if (!strcmp(line, "enabled=1"))
			state->consent = 1;
		else if (!strcmp(line, "enabled=0"))
			state->consent = 0;
		else if (!strncmp(line, "distro=", 7) && valid_distro_name(line + 7)) {
			strcpy(state->distro, line + 7);
		} else if (!strncmp(line, "share=/", 7) && state->shared_count < LR_MAX_SHARED_PATHS) {
			char *share = strdup(line + 6);
			if (!share) {
				free(line);
				fclose(file);
				return -1;
			}
			state->shares[state->shared_count++] = share;
		}
	}
	free(line);
	int failed = ferror(file);
	fclose(file);
	return failed ? -1 : 0;
}

void free_user_state(struct user_state *state)
{
	free(state->config);
	free(state->data);
	free(state->cache);
	for (size_t i = 0; i < state->shared_count; i++)
		free(state->shares[i]);
}

static int lock_directory(const char *directory)
{
	if (ensure_directory(directory) < 0)
		return -1;
	char *path = join_path(directory, ".lock");
	if (!path)
		return -1;
	int fd = open(path, O_RDWR | O_CREAT | O_CLOEXEC | O_NOFOLLOW, 0600);
	free(path);
	if (fd < 0)
		return -1;
	while (flock(fd, LOCK_EX) < 0) {
		if (errno == EINTR)
			continue;
		int error = errno;
		close(fd);
		errno = error;
		return -1;
	}
	return fd;
}

struct atomic_file {
	char *temp;
	FILE *stream;
};

static int begin_atomic_file(struct atomic_file *file, const char *path)
{
	if (asprintf(&file->temp, "%s.XXXXXX", path) < 0)
		return -1;
	int fd = mkstemp(file->temp);
	if (fd >= 0) {
		file->stream = fdopen(fd, "w");
		if (file->stream)
			return 0;
		close(fd);
		unlink(file->temp);
	}
	free(file->temp);
	return -1;
}

static int end_atomic_file(struct atomic_file *file, const char *path, int error)
{
	if (fclose(file->stream) < 0 && !error)
		error = errno;
	if (!error && rename(file->temp, path) < 0)
		error = errno;
	if (error)
		unlink(file->temp);
	free(file->temp);
	errno = error;
	return error ? -1 : 0;
}

static int write_user_option(const char *path, const char *key, const char *value)
{
	FILE *old = fopen(path, "r");
	if (!old && errno != ENOENT)
		return -1;
	struct atomic_file next;
	if (begin_atomic_file(&next, path) < 0) {
		if (old)
			fclose(old);
		return -1;
	}
	int error = 0;
	if (old) {
		char *line = NULL;
		size_t capacity = 0;
		size_t key_length = strlen(key);
		ssize_t n;
		while ((n = getline(&line, &capacity, old)) >= 0) {
			if ((size_t)n > key_length && line[key_length] == '=' && !memcmp(line, key, key_length))
				continue;
			if (fwrite(line, 1, (size_t)n, next.stream) != (size_t)n ||
			    (n && line[n - 1] != '\n' && fputc('\n', next.stream) == EOF)) {
				error = errno;
				break;
			}
		}
		if (!error && ferror(old))
			error = errno ? errno : EIO;
		free(line);
		fclose(old);
	}
	if (!error && fprintf(next.stream, "%s=%s\n", key, value) < 0)
		error = errno;
	return end_atomic_file(&next, path, error);
}

int set_user_option(const struct user_state *state, const char *key, const char *value)
{
	int lock = lock_directory(state->config);
	if (lock < 0)
		return -1;
	char *path = join_path(state->config, "config");
	int result = path ? write_user_option(path, key, value) : -1;
	int error = errno;
	free(path);
	close(lock);
	errno = error;
	return result;
}

static int replace_symlink(const char *target, const char *path)
{
	char *temp;
	if (asprintf(&temp, "%s.XXXXXX", path) < 0)
		return -1;
	int fd = mkstemp(temp);
	if (fd < 0) {
		free(temp);
		return -1;
	}
	close(fd);
	int result = unlink(temp);
	if (!result)
		result = symlink(target, temp);
	if (!result)
		result = rename(temp, path);
	int error = errno;
	if (result)
		unlink(temp);
	free(temp);
	errno = error;
	return result;
}

static int select_default_distro(const struct user_state *state, const char *distro)
{
	if (ensure_directory(state->data) < 0)
		return -1;
	char *path = join_path(state->data, "current");
	if (!path)
		return -1;
	char current[LR_DISTRO_NAME_BYTES + 1];
	ssize_t n = readlink(path, current, sizeof current);
	int result = n == (ssize_t)strlen(distro) && !memcmp(current, distro, (size_t)n)
	    ? 0 : replace_symlink(distro, path);
	free(path);
	return result;
}

int set_default_distro(const struct user_state *state, const char *distro)
{
	int lock = lock_directory(state->config);
	if (lock < 0)
		return -1;
	char *path = join_path(state->config, "config");
	int result = path ? write_user_option(path, "distro", distro) : -1;
	if (!result)
		result = select_default_distro(state, distro);
	int error = errno;
	free(path);
	close(lock);
	errno = error;
	return result;
}

int refresh_default_distro(const struct user_state *state)
{
	int lock = lock_directory(state->config);
	if (lock < 0)
		return -1;
	// Re-read the config under the same lock as --set-default so concurrent
	// invocations cannot restore an old link.
	struct user_state latest = {0};
	int result = load_user_state(&latest);
	if (!result)
		result = select_default_distro(&latest, *latest.distro ? latest.distro : "alpine");
	int error = errno;
	free_user_state(&latest);
	close(lock);
	errno = error;
	return result;
}

int wrappers_match(const struct user_state *state, const char *distro, const char *stamp)
{
	char *path = join_path(state->cache, distro);
	if (!path)
		return 0;
	FILE *file = fopen(path, "r");
	free(path);
	if (!file)
		return 0;
	char line[128];
	int match = fgets(line, sizeof line, file) && !strcmp(line, stamp);
	fclose(file);
	if (!match)
		return 0;
	char *bin;
	if (asprintf(&bin, "%s/%s/bin", state->data, distro) < 0)
		return 0;
	int exists = access(bin, X_OK) == 0;
	free(bin);
	return exists;
}

static int write_wrappers(const char *directory, const char *distro, const char *programs, size_t size)
{
	int dir = open(directory, O_RDONLY | O_DIRECTORY | O_CLOEXEC);
	if (dir < 0)
		return -1;
	char script[sizeof "#!/usr/bin/linux-run --wrapper=\n" + LR_DISTRO_NAME_BYTES];
	int length = snprintf(script, sizeof script, "#!/usr/bin/linux-run --wrapper=%s\n", distro);
	int error = 0;
	const char *end = programs + size;
	for (const char *name = programs; name < end;) {
		const char *next = memchr(name, '\0', (size_t)(end - name));
		if (!next || next - name > NAME_MAX || next == name || strchr(name, '/') ||
		    !strcmp(name, ".") || !strcmp(name, "..")) {
			error = EINVAL;
			break;
		}
		int fd = openat(dir, name, O_WRONLY | O_CREAT | O_EXCL | O_CLOEXEC, 0700);
		name = next + 1;
		if (fd < 0) {
			if (errno == EEXIST)
				continue;
			error = errno;
			break;
		}
		if (write(fd, script, (size_t)length) != length)
			error = errno ? errno : EIO;
		if (close(fd) < 0 && !error)
			error = errno;
		if (error)
			break;
	}
	close(dir);
	errno = error;
	return error ? -1 : 0;
}

static void remove_wrappers(const char *directory)
{
	int fd = open(directory, O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC);
	if (fd < 0)
		return;
	DIR *files = fdopendir(fd);
	if (!files) {
		close(fd);
		return;
	}
	struct dirent *entry;
	while ((entry = readdir(files)) != NULL)
		if (strcmp(entry->d_name, ".") && strcmp(entry->d_name, ".."))
			unlinkat(dirfd(files), entry->d_name, 0);
	closedir(files);
	rmdir(directory);
}

static int publish_wrappers(const char *directory, const char *distro, const char *programs, size_t size)
{
	char *new_path = join_path(directory, "bin-XXXXXX");
	char *link = join_path(directory, "bin");
	if (!new_path || !link) {
		free(new_path);
		free(link);
		return -1;
	}
	char old[11];
	ssize_t old_size = readlink(link, old, sizeof old);
	int result = -1;
	if (mkdtemp(new_path)) {
		if (write_wrappers(new_path, distro, programs, size) == 0)
			result = replace_symlink(strrchr(new_path, '/') + 1, link);
		if (result) {
			int error = errno;
			remove_wrappers(new_path);
			errno = error;
		} else if (old_size == 10 && !memcmp(old, "bin-", 4) &&
		    !memchr(old, '/', (size_t)old_size)) {
			old[old_size] = '\0';
			char *old_path = join_path(directory, old);
			if (old_path) {
				remove_wrappers(old_path);
				free(old_path);
			}
		}
	}
	free(new_path);
	free(link);
	return result;
}

static int save_stamp(const struct user_state *state, const char *distro, const char *stamp)
{
	if (ensure_directory(state->cache) < 0)
		return -1;
	char *path = join_path(state->cache, distro);
	if (!path)
		return -1;
	struct atomic_file file;
	int result = begin_atomic_file(&file, path);
	if (!result) {
		int error = fputs(stamp, file.stream) == EOF ? errno : 0;
		result = end_atomic_file(&file, path, error);
	}
	free(path);
	return result;
}

int install_wrappers(const struct user_state *state, const char *distro, const char *stamp,
    const char *programs, size_t length)
{
	char *directory = join_path(state->data, distro);
	if (!directory)
		return -1;
	int lock = lock_directory(directory);
	if (lock < 0) {
		free(directory);
		return -1;
	}
	int result = publish_wrappers(directory, distro, programs, length);
	if (!result)
		result = save_stamp(state, distro, stamp);
	int error = errno;
	close(lock);
	free(directory);
	errno = error;
	return result;
}
