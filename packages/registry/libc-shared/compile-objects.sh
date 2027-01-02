#!/usr/bin/env bash
# compile-objects.sh <directory>: compile the objects of libc.so into
# <directory>/obj, list them in <directory>/objects, and check that together
# they need nothing that a program does not give a library.
#
# The recipe links what this makes. CI runs only this script when libc changes
# (scripts/ci-pr-check.sh libc-shared): it needs the compiler, but no sysroot,
# no package and not the SDK's own linker.
# WHY shell: it only runs the libc build and LLVM's tools.
set -euo pipefail
REPO_ROOT="$(cd "$(dirname "$0")/../../.." && pwd)"
mkdir -p "$1"
cd "$1"

bash "$REPO_ROOT/scripts/build-musl.sh" --arch wasm32-kandelo --shared-objects "$PWD"

# What only the program can have: its start and exit, the loader, fork and its
# callers, and the records that belong to a thread or to the process. klogctl()
# needs a host interface that the program has to import. Files are named one by
# one, so that a new one is not left out unnoticed.
exclude='
env/__init_tls env/__libc_start_main env/__main_void env/__main_void_adapter env/__wasm_tp
exit/exit ldso/__dlsym ldso/wasm32-kandelo/dladdr ldso/dlclose ldso/dlerror ldso/dlinfo ldso/dlopen
ldso/dlsym ldso/tlsdesc linux/clone linux/klogctl process/vfork process/wasm32-kandelo/_Fork process/wasm32-kandelo/fork
process/wasm32-kandelo/post_fork_child signal/wasm32-kandelo/stack_bounds
signal/wasm32-kandelo/stack_overflow thread/wasm32-kandelo/__set_thread_area
thread/wasm32-kandelo/__kandelo_run_thread thread/wasm32-kandelo/__kandelo_thread_start
thread/wasm32-kandelo/__unmapself thread/wasm32-kandelo/clone
thread/wasm32-kandelo/kandelo_psync
legacy/daemon misc/forkpty misc/wordexp
'
# The linker keeps the functions that start and end threads in a program linked
# with -pthread or -ldl. The others here start threads of their own and are
# called by the program's part of libc, for example by close().
exclude="$exclude
thread/pthread_create thread/thrd_create thread/thrd_exit thread/wasm32-kandelo/pthread_cancel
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

# The SDK compiles the rest against musl's headers. An empty libc.a makes them
# a sysroot for it: nothing links here.
mkdir -p sysroot/include/bits sysroot/lib
cp -R "$REPO_ROOT/libc/musl/include/." sysroot/include/
for headers in "$REPO_ROOT/libc/musl/arch/generic/bits" \
    "$REPO_ROOT/libc/musl-overlay/arch/wasm32-kandelo/bits" obj/include/bits; do
    cp "$headers"/*.h sysroot/include/bits/
done
bash "$REPO_ROOT/scripts/install-overlay-headers.sh" "$PWD/sysroot"
: > sysroot/lib/libc.a
compile() { KANDELO_SYSROOT="$PWD/sysroot" "$REPO_ROOT/sdk/bin/wasm32-kandelo-cc" -O2 -fPIC "$@"; }

# faccessat() falls back to a child made with clone() on kernels without
# faccessat2, which Kandelo has.
cat > clone.c <<'C'
#include <errno.h>
int __clone(int (*function)(void *), void *stack, int flags, void *argument, ...) { return -ENOSYS; }
C
# By relative names, as build-musl.sh compiles: objects record them, and
# libc.so must not depend on where the checkout is.
cp "$REPO_ROOT/libc/glue/compiler_rt.c" compiler_rt.c
cp "$REPO_ROOT/libc/musl-overlay/src/setjmp/wasm32/rt.c" setjmp.c
compile -c clone.c -o obj/clone.lo
compile -c compiler_rt.c -o obj/compiler_rt.lo
compile -fwasm-exceptions -c setjmp.c -o obj/setjmp.lo


# libc.so may need only what every module is given (the registers of its thread)
# and what libc/glue/dlopen.c gives it. Anything else would stop it from
# loading into every program.
find obj -name '*.lo' | LC_ALL=C sort > objects
xargs "$LLVM_BIN/llvm-nm" -u < objects 2>/dev/null | awk '$1 == "U" {print $2}' | LC_ALL=C sort -u > needed
xargs "$LLVM_BIN/llvm-nm" --defined-only < objects 2>/dev/null | awk 'NF == 3 {print $3}' | LC_ALL=C sort -u > defined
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
grep -v '^__kandelo_libc_[0-9a-f]*$' imports > given
if cmp -s expected given; then exit 0; fi

exec >&2
LC_ALL=C comm -13 expected given > new
LC_ALL=C comm -23 expected given > gone
echo "What libc.so needs from a program has changed. Both lists named here are in"
echo "packages/registry/libc-shared/compile-objects.sh."
if [ -s new ]; then
    printf '\nNeeded now, so libc.so would not load into every program:\n'
    while read -r name; do
        echo "  $name, by $(xargs "$LLVM_BIN/llvm-nm" -A -u < objects 2>/dev/null |
            awk -v name="$name" '$NF == name { sub(/:$/, "", $1); print $1 }' | paste -sd ' ' -)"
    done < new
    echo "If only a program can have such an object, because it starts or ends threads"
    echo "or processes or calls the kernel directly, add it to the list \"exclude\"."
    echo "If every program gives the name to its libraries, add it to \"expected\"."
fi
if [ -s gone ]; then
    printf '\nNo longer needed; remove from the list "expected":\n'
    sed 's/^/  /' gone
fi
exit 1
