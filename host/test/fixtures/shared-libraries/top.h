/* The upper library: it depends on libbase. */
#ifndef TOP_H
#define TOP_H
#include "base.h"
BASE_API extern int top_calls;
BASE_API int top_compute(int);
BASE_API base_op top_base_add(void);
BASE_API int top_bump_base(void);
BASE_API int top_thread_sum(void);
#endif
