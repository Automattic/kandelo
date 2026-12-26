/* Built three times, as libone, libtwo and libthree: each has a function of
 * its own called helper, as unrelated libraries do. Build systems hide such
 * functions with a version script. */
#define NAME_2(name) name##_value
#define NAME(name) NAME_2(name)

int helper(void) { return VALUE; }
int (*volatile through_pointer)(void) = helper;
int NAME(LIBRARY)(void) { return 10 * helper() + through_pointer(); }
