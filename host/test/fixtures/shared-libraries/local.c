#include "local.h"

__thread long local_precision = 5;
__thread struct local_state local_state = {"initial", {1, 2, 3, 4}};

const long local_constant = 2;
static const long hidden = 300;
static long own(void) { return 40; }
__thread struct local_pointers local_pointers = {own, local_get, &hidden, &local_constant};

long local_get(void) { return local_precision; }
void local_set(long value) { local_precision = value; }
long *local_address(void) { return &local_precision; }
