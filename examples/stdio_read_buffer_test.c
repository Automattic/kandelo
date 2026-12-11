/* stdio read-buffer semantics.
 *
 * Kandelo's libc gives read-only streams on regular files a larger read
 * buffer, keeps it across an fseek that lands inside the buffered window,
 * and answers ftell from a cached file offset (see
 * libc/musl-overlay/src/internal/kandelo_stdio_impl.h). These checks pin the
 * POSIX behavior that must survive that: data identity across refills and
 * seeks, ungetc and EOF interaction, fflush/fclose offset hand-off, the
 * handle switches XBD 2.5.1 allows without fflush, pipes, devices, setvbuf,
 * read-write and append streams, freopen, errno, and the budget that bounds
 * the memory of many open streams.
 *
 * usage: stdio_read_buffer_test [DIR]   (default /tmp)
 */
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

#define SIZE (300 * 1024 + 123)

static const char *dir = "/tmp";
static unsigned char *data;
static int failures;

#define CHECK(cond, ...) do { if (!(cond)) { \
	fprintf(stderr, "FAIL %s:%d: ", __func__, __LINE__); \
	fprintf(stderr, __VA_ARGS__); fputc('\n', stderr); failures++; return; } } while (0)

/* Printable bytes, so fgets/strlen see whole lines. */
static unsigned char byte_at(long i) { return (unsigned char)('!' + ((i * 131 + (i >> 9)) ^ (i >> 3)) % 90); }

static char *path(const char *name)
{
	static char buf[4][512];
	static int n;
	char *p = buf[n++ & 3];
	snprintf(p, sizeof buf[0], "%s/%s", dir, name);
	return p;
}

static void make_file(const char *name, const unsigned char *bytes, size_t len)
{
	FILE *f = fopen(path(name), "w");
	if (!f || fwrite(bytes, 1, len, f) != len || fclose(f)) {
		perror(name);
		exit(3);
	}
}

static void sequential_reads_match(void)
{
	FILE *f = fopen(path("data.bin"), "r");
	CHECK(f, "fopen: %s", strerror(errno));
	for (long i = 0; i < SIZE; i++) {
		int c = getc(f);
		CHECK(c == data[i], "getc at %ld: %d != %d", i, c, data[i]);
	}
	CHECK(getc(f) == EOF && feof(f) && !ferror(f), "missing EOF");
	CHECK(ftell(f) == SIZE, "ftell at EOF %ld", ftell(f));
	fclose(f);

	/* fread in odd-sized pieces, some larger than the buffer. */
	static unsigned char buf[100000];
	f = fopen(path("data.bin"), "r");
	CHECK(f, "fopen");
	size_t sizes[] = { 1, 7, 1023, 1024, 1025, 4096, 70000, 65536, 99999, 3 };
	long pos = 0;
	for (int k = 0; pos < SIZE; k++) {
		size_t want = sizes[k % 10];
		size_t got = fread(buf, 1, want, f);
		size_t expect = (size_t)(SIZE - pos) < want ? (size_t)(SIZE - pos) : want;
		CHECK(got == expect, "fread %zu at %ld returned %zu", want, pos, got);
		CHECK(!memcmp(buf, data + pos, got), "fread data at %ld", pos);
		pos += got;
		CHECK(ftell(f) == pos, "ftell %ld != %ld", ftell(f), pos);
	}
	fclose(f);
}

static void seeks_inside_and_outside_window(void)
{
	FILE *f = fopen(path("data.bin"), "r");
	CHECK(f, "fopen");
	/* Grow the buffer, then seek around inside and outside it. */
	long targets[] = { 5000, 4000, 4000, 70000, 69999, 1, 200000, 199000,
		SIZE - 1, SIZE, 0, 65535, 65536, 65537, 140000 };
	for (int k = 0; k < (int)(sizeof targets / sizeof targets[0]); k++) {
		long t = targets[k];
		CHECK(fseek(f, t, SEEK_SET) == 0, "fseek %ld: %s", t, strerror(errno));
		CHECK(ftell(f) == t, "ftell after fseek %ld: %ld", t, ftell(f));
		int c = getc(f);
		if (t < SIZE) CHECK(c == data[t], "byte at %ld: %d != %d", t, c, data[t]);
		else CHECK(c == EOF, "byte past end at %ld", t);
		/* Read on a little so the next seek starts from a full window. */
		for (int j = 0; j < 300 && getc(f) != EOF; j++) {}
	}
	/* SEEK_CUR backwards and forwards, including past the window. */
	CHECK(fseek(f, 100000, SEEK_SET) == 0, "fseek");
	CHECK(getc(f) == data[100000], "byte 100000");
	long cur = 100001;
	long deltas[] = { -1, -50, 500, -10000, 30000, 1, -40000, 0 };
	for (int k = 0; k < 8; k++) {
		cur += deltas[k];
		CHECK(fseek(f, deltas[k], SEEK_CUR) == 0, "fseek cur %ld", deltas[k]);
		CHECK(ftell(f) == cur, "ftell %ld != %ld", ftell(f), cur);
		int c = getc(f);
		CHECK(c == data[cur], "SEEK_CUR byte at %ld", cur);
		cur++;
	}
	CHECK(fseek(f, -10, SEEK_END) == 0, "fseek end");
	CHECK(ftell(f) == SIZE - 10, "ftell after SEEK_END");
	CHECK(getc(f) == data[SIZE - 10], "byte after SEEK_END");
	/* fseek to a negative position fails and leaves the position. */
	errno = 0;
	CHECK(fseek(f, -1, SEEK_SET) == -1 && errno == EINVAL, "negative fseek");
	CHECK(ftell(f) == SIZE - 9, "position after failed fseek %ld", ftell(f));
	CHECK(fseek(f, 0, 99) == -1 && errno == EINVAL, "bad whence");
	fclose(f);
}

static void ungetc_does_not_leak_into_window(void)
{
	FILE *f = fopen(path("data.bin"), "r");
	CHECK(f, "fopen");
	for (int i = 0; i < 3000; i++) getc(f);
	CHECK(ungetc('X', f) == 'X', "ungetc");
	CHECK(ftell(f) == 2999, "ftell after ungetc %ld", ftell(f));
	/* fseek discards the pushed-back byte: position 2999 is file data. */
	CHECK(fseek(f, 2999, SEEK_SET) == 0, "fseek");
	CHECK(getc(f) == data[2999], "pushed-back byte survived fseek");
	CHECK(getc(f) == data[3000], "byte after");
	/* Several pushbacks, then a SEEK_CUR of zero. */
	getc(f); getc(f);
	ungetc('a', f);
	ungetc('b', f);
	CHECK(fseek(f, 0, SEEK_CUR) == 0, "fseek 0 cur");
	CHECK(ftell(f) == 3001, "ftell %ld", ftell(f));
	CHECK(getc(f) == data[3001], "SEEK_CUR 0 kept pushback");
	fclose(f);
}

static void eof_is_cleared_by_seek(void)
{
	FILE *f = fopen(path("data.bin"), "r");
	CHECK(f, "fopen");
	CHECK(fseek(f, SIZE - 5, SEEK_SET) == 0, "fseek");
	while (getc(f) != EOF) {}
	CHECK(feof(f), "no EOF");
	CHECK(fseek(f, SIZE - 3, SEEK_SET) == 0 && !feof(f), "fseek kept EOF");
	CHECK(getc(f) == data[SIZE - 3], "byte after EOF seek");
	fclose(f);
}

static void fflush_and_fclose_hand_off_the_offset(void)
{
	int fd = open(path("data.bin"), O_RDONLY);
	CHECK(fd >= 0, "open");
	FILE *f = fdopen(fd, "r");
	CHECK(f, "fdopen");
	for (int i = 0; i < 5000; i++) getc(f);
	CHECK(fflush(f) == 0, "fflush");
	CHECK(lseek(fd, 0, SEEK_CUR) == 5000, "fd offset after fflush %lld",
	      (long long)lseek(fd, 0, SEEK_CUR));
	/* Another handle moves the offset; the stream seeks before reuse. */
	unsigned char raw[100];
	CHECK(read(fd, raw, sizeof raw) == 100 && !memcmp(raw, data + 5000, 100), "raw read");
	CHECK(fseek(f, 0, SEEK_CUR) == 0, "fseek after hand-off");
	CHECK(ftell(f) == 5100, "ftell after hand-off %ld", ftell(f));
	CHECK(getc(f) == data[5100], "stream after hand-off");
	CHECK(lseek(fd, 12345, SEEK_SET) == 12345, "lseek");
	CHECK(fseek(f, 12345, SEEK_SET) == 0 && getc(f) == data[12345], "SEEK_SET after hand-off");
	fclose(f);

	/* fclose of a dup'd stream leaves the shared offset at the stream
	 * position, so unread buffered bytes stay unread. */
	fd = open(path("data.bin"), O_RDONLY);
	CHECK(fd >= 0, "open");
	f = fdopen(dup(fd), "r");
	CHECK(f, "fdopen dup");
	for (int i = 0; i < 70001; i++) getc(f);
	CHECK(fclose(f) == 0, "fclose");
	CHECK(lseek(fd, 0, SEEK_CUR) == 70001, "offset after fclose %lld",
	      (long long)lseek(fd, 0, SEEK_CUR));
	close(fd);
}

/* XBD 2.5.1 lets the application switch to another handle without fflush
 * when the stream is unbuffered or at end of file, and a read() or write()
 * on the descriptor moves the offset implicitly, so the stream needs no
 * fseek afterwards. ftell must then report the descriptor's offset. */
static void unflushed_hand_offs_are_seen(void)
{
	unsigned char raw[4];
	FILE *f = fopen(path("data.bin"), "r");
	CHECK(f && setvbuf(f, NULL, _IONBF, 0) == 0, "setvbuf unbuffered");
	CHECK(ftell(f) == 0 && getc(f) == data[0], "unbuffered start");
	CHECK(read(fileno(f), raw, 4) == 4 && !memcmp(raw, data + 1, 4), "raw read");
	CHECK(ftell(f) == 5, "unbuffered ftell after read() %ld", ftell(f));
	CHECK(getc(f) == data[5], "unbuffered byte after read()");
	fclose(f);

	make_file("eof.bin", data, 5000);
	int fd = open(path("eof.bin"), O_RDWR);
	CHECK(fd >= 0, "open");
	f = fdopen(fd, "r");
	CHECK(f, "fdopen");
	CHECK(ftell(f) == 0, "ftell at start");
	for (int i = 0; i < 2000; i++) CHECK(getc(f) == data[i], "byte %d", i);
	CHECK(ftell(f) == 2000, "ftell mid-file %ld", ftell(f));
	for (int i = 2000; i < 5000; i++) CHECK(getc(f) == data[i], "byte %d", i);
	CHECK(getc(f) == EOF && feof(f), "no EOF");
	CHECK(write(fd, "abc", 3) == 3, "write at EOF");
	CHECK(ftell(f) == 5003, "ftell after write() at EOF %ld", ftell(f));
	CHECK(fseek(f, -3, SEEK_CUR) == 0, "fseek back");
	char got[4] = { 0 };
	CHECK(fread(got, 1, 3, f) == 3 && !memcmp(got, "abc", 3), "bytes written at EOF: %.3s", got);
	CHECK(ftell(f) == 5003, "ftell after reading them %ld", ftell(f));
	fclose(f);
}

/* A device whose lseek succeeds without moving gives fresh bytes after an
 * fseek back, as with upstream musl: only regular files keep the window. */
static void devices_are_not_replayed(void)
{
	FILE *f = fopen("/dev/urandom", "r");
	CHECK(f, "fopen /dev/urandom errno %d", errno);
	unsigned char a[64], b[64];
	CHECK(fread(a, 1, sizeof a, f) == sizeof a, "fread");
	if (fseek(f, -(long)sizeof a, SEEK_CUR) == 0) {
		CHECK(fread(b, 1, sizeof b, f) == sizeof b, "fread after fseek");
		CHECK(memcmp(a, b, sizeof a), "fseek back replayed device bytes");
	}
	fclose(f);
}

static void redirected_stdin_grows_and_syncs(void)
{
	int saved = dup(0);
	int fd = open(path("data.bin"), O_RDONLY);
	CHECK(fd >= 0 && dup2(fd, 0) == 0, "redirect");
	close(fd);
	char line[512];
	long pos = 0;
	while (pos < 200000 && fgets(line, sizeof line, stdin)) {
		size_t n = strlen(line);
		CHECK(!memcmp(line, data + pos, n), "stdin data at %ld", pos);
		pos += n;
	}
	CHECK(ftell(stdin) == pos, "ftell(stdin) %ld != %ld", ftell(stdin), pos);
	CHECK(fflush(stdin) == 0, "fflush(stdin)");
	CHECK(lseek(0, 0, SEEK_CUR) == pos, "stdin offset after fflush");
	CHECK(dup2(saved, 0) == 0, "restore stdin");
	close(saved);
	clearerr(stdin);
}

static void pipes_keep_bufsiz_and_espipe(void)
{
	int p[2];
	CHECK(pipe(p) == 0, "pipe");
	static unsigned char out[3000];
	for (int i = 0; i < 3000; i++) out[i] = (unsigned char)i;
	CHECK(write(p[1], out, sizeof out) == sizeof out, "pipe write");
	close(p[1]);
	FILE *f = fdopen(p[0], "r");
	CHECK(f, "fdopen pipe");
	errno = 0;
	for (int i = 0; i < 1500; i++) CHECK(getc(f) == out[i], "pipe byte %d", i);
	CHECK(errno == 0, "reading a pipe set errno %d", errno);
	/* A pipe stream keeps BUFSIZ refills: two refills consumed 2048. */
	static unsigned char rest[3000];
	ssize_t n = read(p[0], rest, sizeof rest);
	CHECK(n == 3000 - 2 * BUFSIZ, "pipe stream consumed %zd extra bytes", 3000 - n);
	/* Seeking a pipe fails, even to a position still in the buffer. */
	errno = 0;
	CHECK(fseek(f, 0, SEEK_SET) == -1 && errno == ESPIPE, "fseek pipe errno %d", errno);
	errno = 0;
	CHECK(ftell(f) == -1 && errno == ESPIPE, "ftell pipe errno %d", errno);
	fclose(f);
}

static void setvbuf_choices_are_kept(void)
{
	static char user[100];
	FILE *f = fopen(path("data.bin"), "r");
	CHECK(f && setvbuf(f, user, _IOFBF, sizeof user) == 0, "setvbuf");
	for (long i = 0; i < 20000; i++) CHECK(getc(f) == data[i], "user-buffer byte %ld", i);
	CHECK(fseek(f, 50, SEEK_SET) == 0 && getc(f) == data[50], "user-buffer seek");
	fclose(f);

	f = fopen(path("data.bin"), "r");
	CHECK(f && setvbuf(f, NULL, _IONBF, 0) == 0, "setvbuf unbuffered");
	for (long i = 0; i < 3000; i++) CHECK(getc(f) == data[i], "unbuffered byte %ld", i);
	CHECK(fseek(f, 10, SEEK_SET) == 0 && getc(f) == data[10], "unbuffered seek");
	CHECK(ftell(f) == 11, "unbuffered ftell");
	fclose(f);

	/* setvbuf after reading is undefined, but replacing a grown buffer must
	 * not leave the stream reading freed memory or lose its position. */
	f = fopen(path("data.bin"), "r");
	CHECK(f, "fopen");
	for (long i = 0; i < 3000; i++) CHECK(getc(f) == data[i], "byte %ld", i);
	CHECK(setvbuf(f, user, _IOFBF, sizeof user) == 0, "late setvbuf");
	for (long i = 3000; i < 6000; i++) CHECK(getc(f) == data[i], "byte %ld after late setvbuf", i);
	fclose(f);
}

static void read_write_and_append_streams(void)
{
	make_file("rw.bin", data, 100000);
	FILE *f = fopen(path("rw.bin"), "r+");
	CHECK(f, "fopen r+");
	for (int i = 0; i < 5000; i++) CHECK(getc(f) == data[i], "r+ read %d", i);
	CHECK(fseek(f, 0, SEEK_CUR) == 0, "switch to write");
	CHECK(fputs("HELLO", f) >= 0, "write");
	CHECK(fseek(f, 4998, SEEK_SET) == 0, "seek back");
	char got[8] = { 0 };
	CHECK(fread(got, 1, 7, f) == 7, "read back");
	CHECK(got[0] == (char)data[4998] && got[1] == (char)data[4999] && !memcmp(got + 2, "HELLO", 5),
	      "r+ read after write");
	CHECK(ftell(f) == 5005, "r+ ftell %ld", ftell(f));
	fclose(f);

	f = fopen(path("rw.bin"), "a+");
	CHECK(f, "fopen a+");
	for (int i = 0; i < 2000; i++) getc(f);
	/* Input followed by output needs a positioning call (POSIX fopen). */
	CHECK(fseek(f, 0, SEEK_CUR) == 0, "switch to write");
	CHECK(fputs("TAIL", f) >= 0 && fflush(f) == 0, "append");
	CHECK(ftell(f) == 100004, "a+ ftell after append %ld", ftell(f));
	CHECK(fseek(f, 99998, SEEK_SET) == 0, "seek in a+");
	CHECK(fread(got, 1, 6, f) == 6 && !memcmp(got + 2, "TAIL", 4), "a+ read tail");
	fclose(f);
}

static void long_lines_and_scanf_cross_refills(void)
{
	size_t len = 150000;
	unsigned char *line = malloc(len + 64);
	CHECK(line, "malloc");
	memset(line, 'q', len);
	memcpy(line + len, "\n42 17 tail\n", 12);
	make_file("lines.txt", line, len + 12);
	FILE *f = fopen(path("lines.txt"), "r");
	CHECK(f, "fopen");
	char *buf = NULL;
	size_t cap = 0;
	ssize_t n = getline(&buf, &cap, f);
	CHECK(n == (ssize_t)len + 1 && buf[len - 1] == 'q' && buf[len] == '\n', "long getline %zd", n);
	int a = 0, b = 0;
	char word[8] = { 0 };
	CHECK(fscanf(f, "%d %d %7s", &a, &b, word) == 3 && a == 42 && b == 17 && !strcmp(word, "tail"),
	      "fscanf after long line");
	CHECK(ftell(f) == (long)len + 11, "ftell after fscanf %ld", ftell(f));
	free(buf);
	free(line);
	fclose(f);
}

static void freopen_and_many_streams(void)
{
	FILE *f = fopen(path("data.bin"), "r");
	CHECK(f, "fopen");
	for (int i = 0; i < 9000; i++) getc(f);
	f = freopen(path("lines.txt"), "r", f);
	CHECK(f, "freopen");
	CHECK(getc(f) == 'q' && ftell(f) == 1, "freopen data");

	/* A stream that already grew, reopened onto a FIFO, must go back to
	 * BUFSIZ refills: it may not take more shared input than musl would. */
	for (int i = 0; i < 9000; i++) getc(f);
	unlink(path("stdio.fifo"));
	CHECK(mkfifo(path("stdio.fifo"), 0600) == 0, "mkfifo errno %d", errno);
	int rd = open(path("stdio.fifo"), O_RDONLY | O_NONBLOCK);
	int wr = open(path("stdio.fifo"), O_WRONLY);
	CHECK(rd >= 0 && wr >= 0, "open fifo errno %d", errno);
	static unsigned char out[3000];
	for (int i = 0; i < 3000; i++) out[i] = (unsigned char)(i * 7);
	CHECK(write(wr, out, sizeof out) == sizeof out, "fifo write");
	f = freopen(path("stdio.fifo"), "r", f);
	CHECK(f, "freopen fifo errno %d", errno);
	errno = 0;
	for (int i = 0; i < 100; i++) CHECK(getc(f) == out[i], "fifo byte %d", i);
	CHECK(errno == 0, "reading a reopened fifo set errno %d", errno);
	static unsigned char rest[3000];
	ssize_t n = read(rd, rest, sizeof rest);
	CHECK(n == 3000 - BUFSIZ && rest[0] == out[BUFSIZ],
	      "reopened fifo stream consumed %zd bytes", 3000 - n);
	fclose(f);
	close(rd);
	close(wr);
	unlink(path("stdio.fifo"));

	/* Open, read past the first refill and close, many times over. */
	for (int k = 0; k < 200; k++) {
		f = fopen(path("data.bin"), "r");
		CHECK(f, "fopen %d", k);
		long at = (k * 7919L) % (SIZE - 4000);
		CHECK(fseek(f, at, SEEK_SET) == 0, "fseek %d", k);
		for (int i = 0; i < 3000; i++) CHECK(getc(f) == data[at + i], "stream %d byte %d", k, i);
		fclose(f);
	}
	/* Two streams on one file have independent positions. */
	FILE *a = fopen(path("data.bin"), "r"), *b = fopen(path("data.bin"), "r");
	CHECK(a && b, "two fopen");
	for (int i = 0; i < 4000; i++) getc(a);
	CHECK(getc(b) == data[0] && getc(a) == data[4000], "independent streams");
	CHECK(fseek(b, 3999, SEEK_SET) == 0 && getc(b) == data[3999] && getc(a) == data[4001], "independent seeks");
	fclose(a);
	fclose(b);
}

/* All allocated read buffers in a process stay within a budget (1 MiB). A
 * stream past it keeps BUFSIZ refills, which its descriptor offset shows,
 * and every stream reads the right bytes either way. Closing streams frees
 * budget for the next one. */
static void buffer_budget_bounds_open_streams(void)
{
	enum { N = 40 };
	static FILE *s[N];
	int grown = 0, small = 0;
	for (int k = 0; k < N; k++) {
		s[k] = fopen(path("data.bin"), "r");
		CHECK(s[k], "fopen %d errno %d", k, errno);
		for (int i = 0; i < 2 * BUFSIZ; i++)
			CHECK(getc(s[k]) == data[i], "stream %d byte %d", k, i);
		off_t at = lseek(fileno(s[k]), 0, SEEK_CUR);
		if (at == 2 * BUFSIZ) small++;
		else if (at > 2 * BUFSIZ) grown++;
	}
	CHECK(grown > 0 && small > 0 && grown + small == N && grown < N / 2,
	      "%d streams grew and %d kept BUFSIZ refills", grown, small);
	for (int k = 0; k < N; k++) {
		for (int i = 2 * BUFSIZ; i < 70000; i++)
			CHECK(getc(s[k]) == data[i], "stream %d byte %d", k, i);
		CHECK(fclose(s[k]) == 0, "fclose %d", k);
	}
	FILE *f = fopen(path("data.bin"), "r");
	CHECK(f, "fopen after close");
	for (int i = 0; i < 2 * BUFSIZ; i++) CHECK(getc(f) == data[i], "byte %d", i);
	CHECK(lseek(fileno(f), 0, SEEK_CUR) > 2 * BUFSIZ, "stream did not grow after the budget was freed");
	fclose(f);
}

/* How many of 20 streams on data.bin grow before the budget runs out. */
static int streams_that_grow(void)
{
	enum { N = 20 };
	FILE *s[N];
	int grown = 0;
	for (int k = 0; k < N; k++) {
		s[k] = fopen(path("data.bin"), "r");
		if (!s[k]) return -1;
		for (int i = 0; i < 2 * BUFSIZ; i++) getc(s[k]);
		if (lseek(fileno(s[k]), 0, SEEK_CUR) > 2 * BUFSIZ) grown++;
	}
	for (int k = 0; k < N; k++) fclose(s[k]);
	return grown;
}

/* fclose(stdin) gives stdin's grown buffer back to the budget. Runs last:
 * stdin stays closed. */
static void fclose_stdin_releases_its_buffer(void)
{
	int fd = open(path("data.bin"), O_RDONLY);
	CHECK(fd >= 0 && dup2(fd, 0) == 0, "redirect");
	close(fd);
	clearerr(stdin);
	for (int i = 0; i < 3 * BUFSIZ; i++) CHECK(getc(stdin) == data[i], "stdin byte %d", i);
	CHECK(lseek(0, 0, SEEK_CUR) > 3 * BUFSIZ, "stdin did not grow");
	int before = streams_that_grow();
	CHECK(before > 0 && before < 20, "%d of 20 streams grew", before);
	CHECK(fclose(stdin) == 0, "fclose(stdin)");
	int after = streams_that_grow();
	CHECK(after > before, "closing stdin freed no budget: %d then %d streams grew", before, after);
}

int main(int argc, char **argv)
{
	if (argc > 1) dir = argv[1];
	data = malloc(SIZE);
	if (!data) return 3;
	for (long i = 0; i < SIZE; i++) data[i] = byte_at(i);
	/* Newlines every so often so fgets returns lines. */
	for (long i = 97; i < SIZE; i += 211) data[i] = '\n';
	make_file("data.bin", data, SIZE);

	sequential_reads_match();
	seeks_inside_and_outside_window();
	ungetc_does_not_leak_into_window();
	eof_is_cleared_by_seek();
	fflush_and_fclose_hand_off_the_offset();
	unflushed_hand_offs_are_seen();
	devices_are_not_replayed();
	redirected_stdin_grows_and_syncs();
	pipes_keep_bufsiz_and_espipe();
	setvbuf_choices_are_kept();
	read_write_and_append_streams();
	long_lines_and_scanf_cross_refills();
	freopen_and_many_streams();
	buffer_budget_bounds_open_streams();
	fclose_stdin_releases_its_buffer();

	if (failures) {
		fprintf(stderr, "%d stdio read-buffer check(s) failed\n", failures);
		return 1;
	}
	puts("PASS stdio read buffer");
	return 0;
}
