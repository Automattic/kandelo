/*
 * Guest side of host/test/memgroup-control.test.ts: drive kandelo.memgroup.v1
 * from an ordinary process and print each result. The program uses only
 * <kandelo/memgroup.h> and the normal C library.
 */
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

#include <kandelo/memgroup.h>

static void show(const char *path)
{
	char buf[1024];
	int fd = open(path, O_RDONLY);
	if (fd < 0) {
		printf("%s: open errno=%d\n", path, errno);
		return;
	}
	ssize_t n = read(fd, buf, sizeof buf - 1);
	close(fd);
	if (n < 0) {
		printf("%s: read errno=%d\n", path, errno);
		return;
	}
	buf[n] = 0;
	printf("--- %s\n%s", path, buf);
}

int main(void)
{
	struct memgroup_create create = { .memory_bytes = (1 << 20) + 1, .mode = 0750, .fd_flags = MEMGROUP_CLOEXEC };
	strcpy(create.name, "probe");
	int fd = __kandelo_memgroup_v1(&create, sizeof create, MEMGROUP_OP_CREATE);
	printf("create %s\n", fd >= 0 ? "ok" : "failed");
	if (fd < 0) {
		printf("create errno=%d\n", -fd);
		return 1;
	}
	printf("cloexec %d\n", (fcntl(fd, F_GETFD) & FD_CLOEXEC) != 0);
	printf("duplicate-name %d\n", __kandelo_memgroup_v1(&create, sizeof create, MEMGROUP_OP_CREATE));

	struct memgroup_stat stat = { .fd = fd };
	int r = __kandelo_memgroup_v1(&stat, sizeof stat, MEMGROUP_OP_STAT);
	printf("stat %d name=%s bytes=%llu allocated=%llu state=%u rights=%u mode=%o processes=%u\n",
	       r, stat.name, (unsigned long long)stat.memory_bytes, (unsigned long long)stat.allocated_bytes,
	       stat.state, stat.rights, stat.mode, stat.processes);
	unsigned id = stat.id;

	struct stat st;
	printf("fstat %d mode=%o\n", fstat(fd, &st), (unsigned)(st.st_mode & 07777));
	char byte;
	errno = 0;
	printf("read %d errno=%d\n", (int)read(fd, &byte, 1), errno);

	struct memgroup_open open_request = { .rights = MEMGROUP_RIGHT_READ };
	strcpy(open_request.name, "probe");
	int read_only = __kandelo_memgroup_v1(&open_request, sizeof open_request, MEMGROUP_OP_OPEN);
	printf("open-by-name %s\n", read_only >= 0 ? "ok" : "failed");
	struct memgroup_open by_id = { .id = id, .rights = MEMGROUP_RIGHT_JOIN };
	int by_id_fd = __kandelo_memgroup_v1(&by_id, sizeof by_id, MEMGROUP_OP_OPEN);
	printf("open-by-id %s\n", by_id_fd >= 0 ? "ok" : "failed");
	strcpy(open_request.name, "missing");
	printf("open-missing %d\n", __kandelo_memgroup_v1(&open_request, sizeof open_request, MEMGROUP_OP_OPEN));

	struct memgroup_set_exec set_exec = { .fd = read_only };
	printf("set-exec-without-join %d\n", __kandelo_memgroup_v1(&set_exec, sizeof set_exec, MEMGROUP_OP_SET_EXEC));
	printf("bad-size %d\n", __kandelo_memgroup_v1(&set_exec, sizeof set_exec - 1, MEMGROUP_OP_SET_EXEC));
	printf("bad-op %d\n", __kandelo_memgroup_v1(&set_exec, sizeof set_exec, 99));
	set_exec.fd = by_id_fd;
	printf("set-exec %d\n", __kandelo_memgroup_v1(&set_exec, sizeof set_exec, MEMGROUP_OP_SET_EXEC));

	char path[96];
	show("/proc/kandelo/memgroups/computer");
	snprintf(path, sizeof path, "/proc/kandelo/memgroups/%u/status", id);
	show(path);
	snprintf(path, sizeof path, "/proc/kandelo/memgroups/%u/procs", id);
	show(path);
	show("/proc/self/memgroup");

	set_exec.fd = MEMGROUP_NO_FD;
	printf("clear-exec %d\n", __kandelo_memgroup_v1(&set_exec, sizeof set_exec, MEMGROUP_OP_SET_EXEC));

	struct memgroup_kill kill_request = { .fd = read_only };
	printf("kill-without-admin %d\n", __kandelo_memgroup_v1(&kill_request, sizeof kill_request, MEMGROUP_OP_KILL));
	kill_request.fd = fd;
	printf("kill %d\n", __kandelo_memgroup_v1(&kill_request, sizeof kill_request, MEMGROUP_OP_KILL));
	stat.fd = fd;
	__kandelo_memgroup_v1(&stat, sizeof stat, MEMGROUP_OP_STAT);
	printf("state-after-kill %u\n", stat.state);

	/* The group ends with its last descriptor. */
	close(fd);
	close(read_only);
	close(by_id_fd);
	strcpy(open_request.name, "probe");
	printf("open-after-close %d\n", __kandelo_memgroup_v1(&open_request, sizeof open_request, MEMGROUP_OP_OPEN));
	snprintf(path, sizeof path, "/proc/kandelo/memgroups/%u/status", id);
	show(path);
	show("/proc/kandelo/memgroups/computer");
	return 0;
}
