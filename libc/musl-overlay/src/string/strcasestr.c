/* musl's strcasestr compares the needle at every position, which takes time
 * proportional to the product of the two lengths. This is musl's strstr
 * (src/string/strstr.c, the two-way algorithm) with letter case folded, which
 * is linear. GNU programs' configure checks for that: its probe takes about
 * 10^12 steps with the simple loop. It expects SIGALRM to end that, but
 * Kandelo delivers signals at system calls, so the probe ran on for hours. */
#define _GNU_SOURCE
#include <string.h>
#include <strings.h>
#include <stdint.h>

/* tolower for a byte, which in musl only folds ASCII letters. */
static inline unsigned char fold(unsigned char c)
{
	return c-'A' < 26u ? c|32 : c;
}

#define MAX(a,b) ((a)>(b)?(a):(b))
#define MIN(a,b) ((a)<(b)?(a):(b))

#define BITOP(a,b,op) \
 ((a)[(size_t)(b)/(8*sizeof *(a))] op (size_t)1<<((size_t)(b)%(8*sizeof *(a))))

static char *twoway(const unsigned char *h, const unsigned char *n)
{
	const unsigned char *z;
	size_t l, ip, jp, k, p, ms, p0, mem, mem0;
	size_t byteset[32 / sizeof(size_t)] = { 0 };
	size_t shift[256];

	/* Computing length of needle and fill shift table */
	for (l=0; n[l] && h[l]; l++)
		BITOP(byteset, fold(n[l]), |=), shift[fold(n[l])] = l+1;
	if (n[l]) return 0; /* hit the end of h */

	/* Compute maximal suffix */
	ip = -1; jp = 0; k = p = 1;
	while (jp+k<l) {
		if (fold(n[ip+k]) == fold(n[jp+k])) {
			if (k == p) {
				jp += p;
				k = 1;
			} else k++;
		} else if (fold(n[ip+k]) > fold(n[jp+k])) {
			jp += k;
			k = 1;
			p = jp - ip;
		} else {
			ip = jp++;
			k = p = 1;
		}
	}
	ms = ip;
	p0 = p;

	/* And with the opposite comparison */
	ip = -1; jp = 0; k = p = 1;
	while (jp+k<l) {
		if (fold(n[ip+k]) == fold(n[jp+k])) {
			if (k == p) {
				jp += p;
				k = 1;
			} else k++;
		} else if (fold(n[ip+k]) < fold(n[jp+k])) {
			jp += k;
			k = 1;
			p = jp - ip;
		} else {
			ip = jp++;
			k = p = 1;
		}
	}
	if (ip+1 > ms+1) ms = ip;
	else p = p0;

	/* Periodic needle? */
	if (strncasecmp((char *)n, (char *)n+p, ms+1)) {
		mem0 = 0;
		p = MAX(ms, l-ms-1) + 1;
	} else mem0 = l-p;
	mem = 0;

	/* Initialize incremental end-of-haystack pointer */
	z = h;

	/* Search loop */
	for (;;) {
		/* Update incremental end-of-haystack pointer */
		if (z-h < l) {
			/* Fast estimate for MAX(l,63) */
			size_t grow = l | 63;
			const unsigned char *z2 = memchr(z, 0, grow);
			if (z2) {
				z = z2;
				if (z-h < l) return 0;
			} else z += grow;
		}

		/* Check last byte first; advance by shift on mismatch */
		unsigned char last = fold(h[l-1]);
		if (BITOP(byteset, last, &)) {
			k = l-shift[last];
			if (k) {
				if (k < mem) k = mem;
				h += k;
				mem = 0;
				continue;
			}
		} else {
			h += l;
			mem = 0;
			continue;
		}

		/* Compare right half */
		for (k=MAX(ms+1,mem); n[k] && fold(n[k]) == fold(h[k]); k++);
		if (n[k]) {
			h += k-ms;
			mem = 0;
			continue;
		}
		/* Compare left half */
		for (k=ms+1; k>mem && fold(n[k-1]) == fold(h[k-1]); k--);
		if (k <= mem) return (char *)h;
		h += p;
		mem = mem0;
	}
}

char *strcasestr(const char *h, const char *n)
{
	size_t l = strnlen(n, 5);

	/* The two-way search has a set-up cost. */
	if (l < 5) {
		if (!l) return (char *)h;
		for (; *h; h++) if (!strncasecmp(h, n, l)) return (char *)h;
		return 0;
	}
	return twoway((void *)h, (void *)n);
}
