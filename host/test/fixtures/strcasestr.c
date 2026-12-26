/* Compares strcasestr with the simple definition, then runs the probe with
 * which gnulib's configure checks that it takes linear time. */
#define _GNU_SOURCE
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <strings.h>

static char *simple(const char *h, const char *n)
{
    size_t l = strlen(n);
    if (!l) return (char *)h;
    for (; *h; h++)
        if (!strncasecmp(h, n, l)) return (char *)h;
    return 0;
}

int main(void)
{
    /* Letters in both cases, bytes above 127, and the neighbours of A-Z. */
    static const char alphabet[] = "aAbB\xc1\xe1@`[{";
    int found = 0;
    srandom(1);
    for (int i = 0; i < 100000; i++) {
        char h[65], n[25];
        int letters = 1 + random() % 10, hl = random() % 65, nl = random() % 25;
        for (int j = 0; j < hl; j++) h[j] = alphabet[random() % letters];
        for (int j = 0; j < nl; j++) n[j] = alphabet[random() % letters];
        h[hl] = n[nl] = 0;
        if (strcasestr(h, n) != simple(h, n)) {
            printf("wrong result for \"%s\" in \"%s\"\n", n, h);
            return 1;
        }
        found += !!strcasestr(h, n);
    }
    printf("random strings: %s\n", found > 1000 ? "ok" : "too few matches");

    size_t m = 1000000;
    char *h = malloc(2 * m + 2), *n = malloc(m + 2);
    memset(h, 'A', 2 * m);
    strcpy(h + 2 * m, "B");
    memset(n, 'a', m);
    strcpy(n + m, "b");
    printf("long strings: %s\n", strcasestr(h, n) == h + m ? "ok" : "wrong");
    return 0;
}
