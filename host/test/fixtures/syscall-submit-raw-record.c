/*
 * A malformed request from one program must not harm the others. Some calls
 * keep raw arguments because the kernel or host must read them itself
 * (crates/shared/src/host_raw_syscalls.rs); marking one as a marshalled
 * record contradicts that, and is answered with EINVAL. libc never sends
 * such a request, but the header is the program's own memory.
 *
 * A child sends readiness waits that way, with arguments that would be wild
 * addresses to the kernel. The parent checks the answers and then that the
 * computer still runs programs. Used by host/test/syscall-submit.test.ts.
 *
 * WHY C: the request is written as libc's glue writes it, below any wrapper.
 */
#include <errno.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>
#include <bits/kandelo_syscall_marshal.h>
#include "../../../libc/glue/abi_constants.h"
#include "../../../libc/glue/kandelo-syscall-submit.h"

__attribute__((import_module(KANDELO_SYSCALL_SUBMIT_MODULE),
               import_name(KANDELO_SYSCALL_SUBMIT_IMPORT)))
extern int32_t __kandelo_syscall_submit_v2(void *channel, int32_t flags,
                                           int32_t reserved);

__asm__(".globaltype __channel_base, i32\n");
static char *channel_base(void)
{
    char *base;
    __asm__ volatile("global.get __channel_base\nlocal.set %0\n" : "=r"(base));
    return base;
}

static void put(char *at, const void *value, size_t len) { memcpy(at, value, len); }

/* Returns the errno a record-form request for `nr` is answered with. */
static int submit(int32_t nr, const int64_t args[6])
{
    char *base = channel_base(), *data = base + WASM_POSIX_CHANNEL_DATA_OFFSET;
    uint32_t flags = WASM_POSIX_CHANNEL_REQUEST_FLAG_OPAQUE_RECORD, len = KANDELO_RECORD_HEADER_BYTES;
    uint32_t magic = KANDELO_RECORD_MAGIC;
    uint16_t abi = KANDELO_RECORD_ABI, number = (uint16_t)nr;
    int64_t result;
    int32_t error;
    memset(data, 0, KANDELO_RECORD_HEADER_BYTES);
    put(data + KANDELO_RECORD_H_MAGIC, &magic, 4);
    put(data + KANDELO_RECORD_H_RECORD_ABI, &abi, 2);
    put(data + KANDELO_RECORD_H_SYSCALL, &number, 2);
    put(data + KANDELO_RECORD_H_RECORD_LEN, &len, 4);
    put(data + KANDELO_RECORD_H_SCALARS, args, 48);
    put(base + WASM_POSIX_CHANNEL_SYSCALL_OFFSET, &nr, 4);
    put(base + WASM_POSIX_CHANNEL_ARGS_OFFSET, args, 48);
    put(base + WASM_POSIX_CHANNEL_REQUEST_FLAGS_OFFSET, &flags, 4);
    if (__kandelo_syscall_submit_v2(base, 0, 0) != 0) return -1;
    memcpy(&result, base + WASM_POSIX_CHANNEL_RETURN_OFFSET, 8);
    memcpy(&error, base + WASM_POSIX_CHANNEL_ERRNO_OFFSET, 4);
    return result == -1 ? error : 0;
}

int main(void)
{
    /* poll, ppoll, epoll_pwait, select and pselect6: arrays and sets the
     * kernel does not have. */
    static const int32_t calls[] = { 60, 251, 241, 103, 252 };
    for (unsigned i = 0; i < sizeof calls / sizeof *calls; i++) {
        pid_t pid = fork();
        int status;
        if (pid == 0) {
            int select = calls[i] == 103 || calls[i] == 252;
            const int64_t wild[6] = { select ? 64 : 0xfffffff0, select ? 0xfffffff0 : 0x10000000, 0, 0, 0, 0 };
            _exit(submit(calls[i], wild) == EINVAL ? 0 : 1);
        }
        if (pid < 0 || waitpid(pid, &status, 0) != pid || !WIFEXITED(status) || WEXITSTATUS(status) != 0) {
            fprintf(stderr, "syscall %d: status %#x\n", (int)calls[i], status);
            return 1;
        }
    }
    puts("ok");
    return 0;
}
