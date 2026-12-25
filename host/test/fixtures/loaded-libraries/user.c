/* libuser.so: calls libcounter.so directly, through a pointer and by address. */
extern int counter;
int counter_next(void);
int counter_calls(void);

static int (*const next)(void) = counter_next;

int user_step(void)
{
    int sum = counter_next();
    sum += next();
    return sum - counter;
}
int user_calls(void) { return counter_calls(); }
