/*
 * kandelo.syscall-submit.v2, like version 1, defines no flags: nonzero
 * flags or reserved answer -EINVAL without touching the channel. A null
 * channel proves it, since publishing a request there would never
 * complete. Used by host/test/syscall-submit.test.ts.
 */
#include <stdint.h>
#include <stdio.h>
#include "../../../libc/glue/kandelo-syscall-submit.h"

__attribute__((import_module(KANDELO_SYSCALL_SUBMIT_MODULE),
               import_name(KANDELO_SYSCALL_SUBMIT_IMPORT)))
extern int32_t __kandelo_syscall_submit_v2(void *channel, int32_t flags,
                                           int32_t reserved);

int main(void)
{
    if (__kandelo_syscall_submit_v2((void *)0, 1, 0) != -22)
        return 1;
    if (__kandelo_syscall_submit_v2((void *)0, 0, 1) != -22)
        return 2;
    puts("ok");
    return 0;
}
