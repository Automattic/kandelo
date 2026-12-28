#include "plain.h"

/* A second library that uses the first one's variable and function. Its
 * constructor already does: GLib's object library hashes names this way. The
 * program defines the function's address and has the variable. */
__attribute__((constructor)) static void start(void)
{
    int (*volatile twice)(int) = plain_double;
    plain_early = twice(21);
}
int plain_user(void)
{
    return plain_counter_alias == plain_counter && plain_where == &plain_counter &&
           plain_double_address() == plain_double;
}
