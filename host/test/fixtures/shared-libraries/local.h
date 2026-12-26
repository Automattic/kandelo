/* A library's thread-local variables, as MPFR's are: part of its interface. */
struct local_state { char name[16]; long values[4]; };
extern __thread long local_precision;
extern __thread struct local_state local_state;
/* The library's own addresses, as in MPFR's caches of constants. */
struct local_pointers { long (*own)(void), (*shared)(void); const long *hidden, *visible; };
extern __thread struct local_pointers local_pointers;
extern const long local_constant;
/* The program defines this one, and a library uses it. */
extern __thread int program_local;
long local_get(void);
void local_set(long);
long *local_address(void);
