/* The lower library of the shared-library fixture. */
#ifndef BASE_H
#define BASE_H
#define BASE_API __attribute__((visibility("default")))
typedef int (*base_op)(int, int);

BASE_API extern int base_counter;
BASE_API extern const char *const base_names[2];
BASE_API extern base_op base_ops[2];

BASE_API int base_add(int, int);
BASE_API int base_multiply(int, int);
BASE_API base_op base_add_address(void);
BASE_API int base_apply(int (*callback)(void *, int), void *context, int count);
BASE_API int base_sum(const int *values, int count);
BASE_API void base_store(int *out, int value);
BASE_API int base_open_missing(void);
BASE_API int *base_thread_value(void);
/* What a thread that libbase's constructor started gets from `callback`. */
BASE_API long base_in_early_thread(long (*callback)(void));
BASE_API int base_early_result(void);
/* Whether dlopen in libbase's constructor returned libtop constructed. */
BASE_API int base_opened_later(void);
BASE_API int base_fork(void);
BASE_API void base_log(const char *event);
BASE_API const char *base_events(void);

/* Calls that libbase makes to its own functions. program-a defines the first
 * two as well. */
BASE_API int base_replaceable(void);
BASE_API int base_ordinary(void);
BASE_API int base_not_replaced(void);
BASE_API int base_call_replaceable(void);
BASE_API int base_call_ordinary(void);
BASE_API int base_call_not_replaced(void);

/* What the library takes from the program that links it. */
extern int program_value;
extern int program_hook(int);
/* Called by the constructor of libbase, before libtop's has run. */
extern int program_early(void);
BASE_API int base_use_program(int);
BASE_API int *base_program_value_address(void);
#endif
