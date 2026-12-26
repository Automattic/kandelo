#include "local.h"

/* A second library that uses the first one's variables, and has its own. */
static __thread long calls;
long local_user(void) { return ++calls * 1000 + local_precision * 10 + local_state.values[2]; }
int local_user_program(void) { return program_local; }
int local_user_agrees(void) { return &local_precision == local_address(); }
