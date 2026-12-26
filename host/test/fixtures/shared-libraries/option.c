/* Built three times, as libone, libtwo and libthree: each has a function of
 * its own called helper, as unrelated libraries do. Build systems hide such
 * functions with a version script. Each also links -lkandelo-mprotect for
 * itself. */
#include <errno.h>
#include <sys/mman.h>

#define NAME_2(name, suffix) name##suffix
#define NAME(name, suffix) NAME_2(name, suffix)

int helper(void) { return VALUE; }
int (*volatile through_pointer)(void) = helper;
int NAME(LIBRARY, _value_plus)(int more) { return VALUE + more; }
int NAME(LIBRARY, _value)(void)
{
    static _Alignas(65536) char page[65536];
    if (mprotect(page, sizeof(page), PROT_READ | PROT_WRITE)) return -10;
    if (!mprotect(page, sizeof(page), PROT_READ) || errno != ENOTSUP) return -11;
    return 10 * helper() + through_pointer();
}
