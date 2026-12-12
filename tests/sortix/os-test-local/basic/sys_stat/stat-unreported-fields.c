#include <sys/stat.h>

#include <fcntl.h>
#include <inttypes.h>
#include <stdlib.h>
#include <unistd.h>

#include "../basic.h"

static __attribute__((noinline)) void dirty_stack(void)
{
	volatile unsigned char scratch[4096];
	for ( size_t i = 0; i < sizeof(scratch); i++ )
		scratch[i] = 0x6a;
}

static void check_stat_fields(const char* label, const struct stat* st)
{
	if ( st->st_rdev != 0 )
		errx(1, "%s: st_rdev was %ju, expected 0", label,
		     (uintmax_t) st->st_rdev);
	if ( st->st_size != 1 )
		errx(1, "%s: st_size was %jd, expected 1", label,
		     (intmax_t) st->st_size);
	/* A one-byte tmpfs file occupies one 512-byte accounting block. */
	if ( st->st_blksize != 32768 )
		errx(1, "%s: st_blksize was %jd, expected 32768", label,
		     (intmax_t) st->st_blksize);
	if ( st->st_blocks != 1 )
		errx(1, "%s: st_blocks was %jd, expected 1", label,
		     (intmax_t) st->st_blocks);
}

int main(void)
{
	char path[] = "/tmp/kandelo-stat-fields.XXXXXX";
	int fd = mkstemp(path);
	if ( fd < 0 )
		err(1, "mkstemp");

	char byte = 0;
	if ( write(fd, &byte, 1) != 1 )
		err(1, "write");

	struct stat st;
	dirty_stack();
	if ( fstat(fd, &st) < 0 )
		err(1, "fstat");
	check_stat_fields("fstat", &st);

	dirty_stack();
	if ( stat(path, &st) < 0 )
		err(1, "stat");
	check_stat_fields("stat", &st);

	dirty_stack();
	if ( lstat(path, &st) < 0 )
		err(1, "lstat");
	check_stat_fields("lstat", &st);

	if ( close(fd) < 0 )
		err(1, "close");
	if ( unlink(path) < 0 )
		err(1, "unlink");
	return 0;
}
