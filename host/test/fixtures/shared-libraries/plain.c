#include "plain.h"

int plain_counter = 41;
/* Another name of the same variable. */
extern int plain_counter_alias __attribute__((alias("plain_counter")));
/* An initial value the loader has to relocate. */
int *plain_where = &plain_counter;
const char *plain_names[3] = {"zero", "one", "two"};
int plain_events;

__attribute__((constructor)) static void start(void) { plain_events = plain_counter; }

int plain_bump(void) { return ++plain_counter; }
int *plain_address(void) { return &plain_counter; }
int plain_double(int x) { return 2 * x; }
int (*plain_double_address(void))(int) { return plain_double; }
