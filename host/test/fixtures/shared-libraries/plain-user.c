#include "plain.h"

/* A second library that uses the first one's variable and function. */
int plain_user(void)
{
    return plain_counter_alias == plain_counter && plain_where == &plain_counter &&
           plain_double_address() == plain_double;
}
