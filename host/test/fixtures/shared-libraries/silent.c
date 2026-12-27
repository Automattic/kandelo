/* Uses libone, but is linked without naming it. */
int one_value(void);
volatile int silent_base = 100;
int silent_value(void) { return silent_base + one_value(); }
