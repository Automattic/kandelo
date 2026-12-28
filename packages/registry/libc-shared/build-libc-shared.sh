#!/usr/bin/env bash
# Link libc.so from the same musl sources and overlay as the SDK's libc.a.
# WHY shell: it only runs the libc build and the SDK's linker.
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
source "$REPO_ROOT/scripts/package-build-roots.sh"
source "$REPO_ROOT/sdk/activate.sh"
kandelo_package_prepare_build_roots "$SCRIPT_DIR" wasm32
WORK_DIR="$(kandelo_package_make_work_dir libc-shared)"
trap 'rm -rf "$WORK_DIR"' EXIT

bash "$REPO_ROOT/scripts/build-musl.sh" --arch wasm32posix --shared-objects "$WORK_DIR"
cd "$WORK_DIR"

# What only the program can have: its start and exit, the loader, fork and its
# callers, and the records that belong to a thread or to the process. klogctl()
# needs a host interface that the program has to import. Files are named one by
# one, so that a new one is not left out unnoticed.
exclude='
env/__init_tls env/__libc_start_main env/__main_void env/__main_void_adapter env/__wasm_tp
exit/exit ldso/__dlsym ldso/wasm32posix/dladdr ldso/dlclose ldso/dlerror ldso/dlinfo ldso/dlopen
ldso/dlsym ldso/tlsdesc linux/clone linux/klogctl process/_Fork process/vfork process/wasm32posix/fork
process/wasm32posix/post_fork_child signal/wasm32posix/stack_bounds
signal/wasm32posix/stack_overflow thread/wasm32posix/__set_thread_area
thread/wasm32posix/__unmapself thread/wasm32posix/__wasm_thread_init thread/wasm32posix/clone
thread/wasm32posix/kandelo_psync
legacy/daemon misc/forkpty misc/wordexp
'
# The linker keeps the functions that start and end threads in a program linked
# with -pthread or -ldl. The others here start threads of their own and are
# called by the program's part of libc, for example by close().
exclude="$exclude
thread/pthread_create thread/thrd_create thread/thrd_exit thread/wasm32posix/pthread_cancel
aio/aio aio/aio_suspend aio/lio_listio mq/mq_notify time/timer_create time/timer_delete
"
set -f
for name in $exclude; do
    set +f
    # A misspelled or renamed file must not slip into libc.so.
    for object in obj/src/$name.lo; do rm "$object"; done
    set -f
done
set +f
rm -rf obj/crt obj/ldso

# faccessat() falls back to a child made with clone() on kernels without
# faccessat2, which Kandelo has.
cat > clone.c <<'C'
#include <errno.h>
int __clone(int (*function)(void *), void *stack, int flags, void *argument, ...) { return -ENOSYS; }
C
wasm32posix-cc -O2 -fPIC -c clone.c -o obj/clone.lo
wasm32posix-cc -O2 -fPIC -c "$REPO_ROOT/libc/glue/compiler_rt.c" -o obj/compiler_rt.lo
wasm32posix-cc -O2 -fPIC -fwasm-exceptions -c "$REPO_ROOT/libc/musl-overlay/src/setjmp/wasm32/rt.c" -o obj/setjmp.lo

# libc.so may need only what every module is given (the registers of its thread)
# and what libc/glue/dlopen.c gives it. Anything else would stop it from
# loading into every program.
find obj -name '*.lo' | LC_ALL=C sort > objects
xargs wasm32posix-nm -u < objects 2>/dev/null | awk '$1 == "U" {print $2}' | LC_ALL=C sort -u > needed
xargs wasm32posix-nm --defined-only < objects 2>/dev/null | awk 'NF == 3 {print $3}' | LC_ALL=C sort -u > defined
LC_ALL=C comm -23 needed defined > imports
LC_ALL=C sort > expected <<'NAMES'
__c_longjmp
__indirect_function_table
__kandelo_psync_call
__kandelo_psync_enable
__kandelo_thread_pointer
__memory_base
__stack_base
__stack_check_suspend
__stack_high
__stack_limit
__stack_low
__stack_pointer
__syscall0
__syscall1
__syscall2
__syscall3
__syscall4
__syscall5
__syscall6
__table_base
__tls_base
__kandelo_caught_handler_depth
__kandelo_longjmp_cleanup
exit
NAMES
grep -v '^__kandelo_libc_[0-9a-f]*$' imports | diff -u expected - || {
    echo "libc.so would need symbols that a program does not give it" >&2
    exit 1
}

xargs wasm32posix-cc -shared -O2 -o libc.so \
    -Wl,-soname,libc.musl-wasm32.so.1 -Wl,--kandelo-libc -Wl,--kandelo-table-bound-dynsym < objects

export WASM_POSIX_INSTALL_LOCAL_MIRROR=0
export WASM_POSIX_INSTALL_FORK_INSTRUMENTATION=auto
source "$REPO_ROOT/scripts/install-local-binary.sh"
install_local_binary libc-shared libc.so libc-shared.so
