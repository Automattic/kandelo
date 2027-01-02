#!/bin/bash
set -euo pipefail

# Build musl libc as a static library targeting wasm32 or wasm64.
#
# Usage:
#   scripts/build-musl.sh              # build wasm32-kandelo (default)
#   scripts/build-musl.sh --arch wasm64-kandelo   # build wasm64-kandelo
#   scripts/build-musl.sh --shared-objects <dir>   # compile libc.so's objects
#
# Approach:
#   1. Copy musl and its overlays into an invocation-private source tree
#   2. Write config.mak directly (bypassing configure which doesn't know our arch)
#   3. Run make to build libc.a and CRT objects
#   4. Install headers + libs into sysroot/

REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
MUSL_DIR="$REPO_ROOT/libc/musl"
OVERLAY_DIR="$REPO_ROOT/libc/musl-overlay"

# Parse arguments
ARCH="wasm32-kandelo"
ENSURE=0
CORE_ONLY=0
SHARED_OBJECTS=
while [ $# -gt 0 ]; do
    case "$1" in
        --arch) ARCH="$2"; shift 2 ;;
        --ensure) ENSURE=1; shift ;;
        --core-only) CORE_ONLY=1; shift ;;
        # Only compile the objects of libc.so, position-independent, into
        # <dir>/obj. packages/registry/libc-shared links them.
        --shared-objects) SHARED_OBJECTS="$2"; shift 2 ;;
        *) echo "Unknown argument: $1" >&2; exit 1 ;;
    esac
done

case "$ARCH" in
    wasm32-kandelo)
        TARGET="wasm32-unknown-unknown"
        SYSROOT="$REPO_ROOT/sysroot"
        SETJMP_DIR="wasm32"
        SIGSETJMP_DIR="wasm32-kandelo"
        ;;
    wasm64-kandelo)
        TARGET="wasm64-unknown-unknown"
        SYSROOT="$REPO_ROOT/sysroot64"
        SETJMP_DIR="wasm32"  # TODO: may need wasm64 variant
        SIGSETJMP_DIR="wasm32-kandelo"  # Same signal implementation
        ;;
    *)
        echo "Error: unsupported arch '$ARCH'. Use wasm32-kandelo or wasm64-kandelo." >&2
        exit 1
        ;;
esac

if [ -z "${LLVM_BIN:-}" ]; then
    if [ -n "${LLVM_PREFIX:-}" ]; then
        LLVM_BIN="$LLVM_PREFIX/bin"
    else
        echo "Error: LLVM_BIN is not set. Run scripts/dev-shell.sh or set LLVM_BIN/LLVM_PREFIX." >&2
        exit 1
    fi
fi
export LLVM_BIN
CC="$LLVM_BIN/clang"
AR="$LLVM_BIN/llvm-ar"
RANLIB="$LLVM_BIN/llvm-ranlib"

# Verify toolchain exists
for tool in "$CC" "$AR" "$RANLIB"; do
    if [ ! -x "$tool" ]; then
        echo "Error: $tool not found. Run scripts/dev-shell.sh or set LLVM_BIN/LLVM_PREFIX." >&2
        exit 1
    fi
done

# The headers that hold ABI constants are generated from Rust. The input hash
# below reads them, and so does the compiler.
node "$REPO_ROOT/host/scripts/ensure-bindings.mjs"

# The KandeloCallTypes compiler plugin: every libc object carries the
# `kandelo.calltypes` facts fork instrumentation reads, like any object the
# SDK compiles (docs/sdk-guide.md "Compiler facts for fork instrumentation").
# The SDK builds and caches the plugin for this exact compiler; musl is
# compiled with $CC directly, so ask it for the path and pass the SDK's
# flags. musl makes no call the plugin's rule for unprototyped function
# pointers changes; step 1's exit.c edit keeps it so.
CALLTYPES_PLUGIN="$(bash "$REPO_ROOT/scripts/calltypes-plugin.sh" "$CC")"
CALLTYPES_FLAGS="-Xclang -fsanitize=cfi-icall -Xclang -fsanitize-trap=cfi-icall -Xclang -flto-unit -Xclang -fwhole-program-vtables -Xclang -load -Xclang $CALLTYPES_PLUGIN -Xclang -add-plugin -Xclang kandelo-fncasts -fpass-plugin=$CALLTYPES_PLUGIN"
# Clang's -mno-red-zone is x86-only. The cc1 flag gives each function the
# noredzone attribute, so a wasm leaf moves __stack_pointer before writing
# its frame and the SDK's linear-memory stack check sees that frame.
RED_ZONE_FLAGS="-Xclang -disable-red-zone"

source "$REPO_ROOT/scripts/musl-build-state.sh"
INPUT_HASH="$(kandelo_musl_input_hash "$REPO_ROOT" "$ARCH" "$CC" "$CALLTYPES_PLUGIN")"
# A nested graphics dependency resolve may check core freshness while the
# outer builder still holds its lock. The complete stamped core is safe to use.
if [ -z "$SHARED_OBJECTS" ] && [ "$ENSURE" = 1 ] && [ "${KANDELO_BOOTSTRAP_FORCE_REBUILD:-0}" != 1 ] && \
    kandelo_musl_is_current "$SYSROOT" "$INPUT_HASH"; then
    echo "==> $ARCH musl sysroot is current ($INPUT_HASH)"
    # The GL driver is a separately stamped layer that every sysroot user
    # needs for -lEGL -lGLESv2, so --core-only installs it too.
    bash "$REPO_ROOT/scripts/build-gl-driver.sh" --arch "$ARCH"
    if [ "$CORE_ONLY" = 0 ]; then
        bash "$REPO_ROOT/scripts/build-dri-stubs.sh" --arch "$ARCH"
    fi
    exit 0
fi

# Each architecture has a separate output lock and private source tree. The
# historical in-place overlay/clean raced wasm32 against wasm64 and modified
# the user's musl submodule. Never edit that input while producing the SDK.
if [ -z "$SHARED_OBJECTS" ] && [ "${KANDELO_MUSL_BUILD_LOCK:-}" != "$SYSROOT" ]; then
    KANDELO_MUSL_BUILD_LOCK="$SYSROOT" exec python3 -c '
import fcntl, os, sys
lock = open(sys.argv[1], "w")
fcntl.flock(lock, fcntl.LOCK_EX)
os.set_inheritable(lock.fileno(), True)
os.execvp(sys.argv[2], sys.argv[2:])
' "$SYSROOT.build-lock" bash "$0" --arch "$ARCH" \
        $([ "$ENSURE" = 1 ] && printf '%s' --ensure) \
        $([ "$CORE_ONLY" = 1 ] && printf '%s' --core-only)
fi
BUILD_ROOT="$(mktemp -d "${SHARED_OBJECTS:-$REPO_ROOT}/.musl-build-$ARCH.XXXXXX")"
FINAL_SYSROOT="$SYSROOT"
MUSL_INPUT_DIR="$MUSL_DIR"
MUSL_DIR="$BUILD_ROOT/source"
SYSROOT="$BUILD_ROOT/sysroot"
cleanup() {
    if [ -d "$BUILD_ROOT/previous" ] && [ ! -e "$FINAL_SYSROOT" ]; then
        mv "$BUILD_ROOT/previous" "$FINAL_SYSROOT"
    fi
    rm -rf "$BUILD_ROOT"
}
trap cleanup EXIT
cp -a "$MUSL_INPUT_DIR" "$MUSL_DIR"

# ---------------------------------------------------------------
# 0. Preconditions
# ---------------------------------------------------------------
# WHY this check exists: with `libc/musl` uninitialized the overlay copy below
# fails, but this script previously reported success anyway, leaving a partial
# `libc/musl/arch` tree and no sysroot. The failure then resurfaced much later
# as a confusing missing-sysroot error naming neither the submodule nor this
# script. A step that cannot do its job must say so, at the point it cannot do
# it -- the platform's rule is truthful failure over convenient illusion.
if [ ! -d "$MUSL_DIR/arch" ] || [ ! -f "$MUSL_DIR/Makefile" ]; then
    echo "Error: the musl submodule at $MUSL_DIR is not initialized." >&2
    echo "       Expected $MUSL_DIR/arch and $MUSL_DIR/Makefile to exist." >&2
    echo "       Run:  git submodule update --init --recursive libc/musl" >&2
    exit 1
fi
if [ ! -d "$OVERLAY_DIR/arch/$ARCH" ]; then
    echo "Error: no overlay for arch '$ARCH' at $OVERLAY_DIR/arch/$ARCH." >&2
    exit 1
fi

# ---------------------------------------------------------------
# 1. Copy overlay files into musl source tree
# ---------------------------------------------------------------
echo "==> Copying overlay files for $ARCH..."
rm -rf "$MUSL_DIR/arch/$ARCH"
cp -r "$OVERLAY_DIR/arch/$ARCH" "$MUSL_DIR/arch/"

# Copy source file overlays (e.g., Wasm-specific __libc_start_main.c)
# First, clean arch-specific dirs in musl tree to remove stale overlay files
if [ -d "$OVERLAY_DIR/src" ]; then
    find "$OVERLAY_DIR/src" -type d -name wasm32-kandelo | while read dir; do
        rel="${dir#$OVERLAY_DIR/src/}"
        rm -rf "$MUSL_DIR/src/$rel"
    done
    cp -r "$OVERLAY_DIR/src/"* "$MUSL_DIR/src/"

    # For wasm64-kandelo: copy wasm32-kandelo source overrides as wasm64-kandelo
    # (same source code, just different arch dir name for musl's build system)
    if [ "$ARCH" = "wasm64-kandelo" ]; then
        find "$OVERLAY_DIR/src" -type d -name wasm32-kandelo | while read dir; do
            rel="${dir#$OVERLAY_DIR/src/}"
            parent="$(dirname "$rel")"
            rm -rf "$MUSL_DIR/src/$parent/wasm64-kandelo"
            cp -r "$dir" "$MUSL_DIR/src/$parent/wasm64-kandelo"
        done
    fi
fi

# The installed overlay headers are normally copied after `make install`, but
# limits are also compiled into musl's sysconf implementation, and pthread
# overrides consume generated syscall numbers. Stage the complete reserved
# Kandelo header namespace in the source tree before `make`.
#
# WHY: this must be a mirror, not an additive copy. Otherwise renaming a
# generated header leaves the old contract in musl's source tree, and
# `make install` republishes it into every subsequently rebuilt sysroot.
cp "$OVERLAY_DIR/include/limits.h" "$MUSL_DIR/include/limits.h"
mkdir -p "$MUSL_DIR/include/bits"
find "$MUSL_DIR/include/bits" -maxdepth 1 \
    \( -type f -o -type l \) -name 'kandelo_*.h' -delete
KANDELO_GENERATED_HEADERS=("$OVERLAY_DIR"/include/bits/kandelo_*.h)
if [ ! -f "${KANDELO_GENERATED_HEADERS[0]}" ]; then
    echo "Error: no generated Kandelo bits headers found in $OVERLAY_DIR/include/bits" >&2
    exit 1
fi
cp "${KANDELO_GENERATED_HEADERS[@]}" "$MUSL_DIR/include/bits/"

# Kandelo has no System V STREAMS, so the sysroot does not ship musl's
# <stropts.h>, <sys/stropts.h> or isastream(), the one function built from
# them. POSIX.1-2024 removed STREAMS, and glibc dropped the header in 2.30.
# Code that finds the header assumes STREAMS work: Ruby's pty extension
# pushes the ptem and ldterm modules onto every new terminal when I_PUSH is
# defined and the target is not Linux, and PTY.open fails. Without the
# header, configure checks and #ifdefs take the path they take on glibc.
rm -f "$MUSL_DIR/include/stropts.h" "$MUSL_DIR/include/sys/stropts.h" \
    "$MUSL_DIR/src/legacy/isastream.c"

# musl's src/internal/syscall.h uses syscall_arg_t for the public
# varargs syscall() path and also hard-codes it into the non-varargs
# __syscall_cp() cancellation-point prototype. On wasm32-kandelo those
# two paths intentionally differ:
#
#   - syscall_arg_t must remain long/i32 because syscall(long, ...)
#     reads varargs with va_arg(ap, syscall_arg_t); widening that type
#     would read past 32-bit caller arguments.
#   - __syscall_cp() is not variadic and must use the same widened i64
#     slots as __syscallN so cancellation-point syscalls preserve
#     64-bit offsets/lengths and match libc/glue/channel_syscall.c's
#     wasm function signature.
#
# Let arch/syscall_arch.h opt into separate syscall-number and argument
# types while keeping upstream musl behavior for arches that define neither.
python3 - "$MUSL_DIR/src/internal/syscall.h" <<'PY'
from pathlib import Path
import sys

path = Path(sys.argv[1])
text = path.read_text()

default_block = """#ifndef SYSCALL_CP_NR_T
#define SYSCALL_CP_NR_T syscall_arg_t
#endif
#ifndef SYSCALL_CP_ARG_T
#define SYSCALL_CP_ARG_T syscall_arg_t
#endif

"""
old_default_block = """#ifndef SYSCALL_CP_ARG_T
#define SYSCALL_CP_ARG_T syscall_arg_t
#endif

"""
insert_after = """#endif

"""
if "SYSCALL_CP_NR_T" not in text:
    if old_default_block in text:
        text = text.replace(old_default_block, default_block, 1)
    elif "SYSCALL_CP_ARG_T" in text:
        raise SystemExit("build-musl: found an unknown partial syscall-cp type patch")
    else:
        marker = insert_after + "hidden long __syscall_ret"
        if marker not in text:
            raise SystemExit("build-musl: could not patch syscall.h: insertion marker not found")
        text = text.replace(marker, insert_after + default_block + "hidden long __syscall_ret", 1)

old_proto = """__syscall_cp(syscall_arg_t, syscall_arg_t, syscall_arg_t, syscall_arg_t,
\t             syscall_arg_t, syscall_arg_t, syscall_arg_t)"""
intermediate_proto = """__syscall_cp(SYSCALL_CP_ARG_T, SYSCALL_CP_ARG_T, SYSCALL_CP_ARG_T, SYSCALL_CP_ARG_T,
\t             SYSCALL_CP_ARG_T, SYSCALL_CP_ARG_T, SYSCALL_CP_ARG_T)"""
new_proto = """__syscall_cp(SYSCALL_CP_NR_T, SYSCALL_CP_ARG_T, SYSCALL_CP_ARG_T, SYSCALL_CP_ARG_T,
\t             SYSCALL_CP_ARG_T, SYSCALL_CP_ARG_T, SYSCALL_CP_ARG_T)"""
for candidate in (old_proto, intermediate_proto):
    if candidate in text:
        text = text.replace(candidate, new_proto, 1)
        break
else:
    if new_proto not in text:
        raise SystemExit("build-musl: could not patch syscall.h: __syscall_cp prototype not found")

path.write_text(text)
PY

python3 - "$MUSL_DIR/src/thread/__syscall_cp.c" <<'PY'
from pathlib import Path
import sys

path = Path(sys.argv[1])
text = path.read_text()

replacements = [
    (
        """static long sccp(syscall_arg_t nr,
                 syscall_arg_t u, syscall_arg_t v, syscall_arg_t w,
                 syscall_arg_t x, syscall_arg_t y, syscall_arg_t z)""",
        """static long sccp(SYSCALL_CP_ARG_T nr,
                 SYSCALL_CP_ARG_T u, SYSCALL_CP_ARG_T v, SYSCALL_CP_ARG_T w,
                 SYSCALL_CP_ARG_T x, SYSCALL_CP_ARG_T y, SYSCALL_CP_ARG_T z)""",
        """static long sccp(SYSCALL_CP_NR_T nr,
                 SYSCALL_CP_ARG_T u, SYSCALL_CP_ARG_T v, SYSCALL_CP_ARG_T w,
                 SYSCALL_CP_ARG_T x, SYSCALL_CP_ARG_T y, SYSCALL_CP_ARG_T z)""",
    ),
    (
        """long (__syscall_cp)(syscall_arg_t nr,
                    syscall_arg_t u, syscall_arg_t v, syscall_arg_t w,
                    syscall_arg_t x, syscall_arg_t y, syscall_arg_t z)""",
        """long (__syscall_cp)(SYSCALL_CP_ARG_T nr,
                    SYSCALL_CP_ARG_T u, SYSCALL_CP_ARG_T v, SYSCALL_CP_ARG_T w,
                    SYSCALL_CP_ARG_T x, SYSCALL_CP_ARG_T y, SYSCALL_CP_ARG_T z)""",
        """long (__syscall_cp)(SYSCALL_CP_NR_T nr,
                    SYSCALL_CP_ARG_T u, SYSCALL_CP_ARG_T v, SYSCALL_CP_ARG_T w,
                    SYSCALL_CP_ARG_T x, SYSCALL_CP_ARG_T y, SYSCALL_CP_ARG_T z)""",
    ),
]
for upstream, intermediate, final in replacements:
    for candidate in (upstream, intermediate):
        if candidate in text:
            text = text.replace(candidate, final, 1)
            break
    else:
        if final not in text:
            raise SystemExit(f"build-musl: could not patch __syscall_cp.c pattern: {upstream.splitlines()[0]}")

path.write_text(text)
PY

# A thread's start routine runs inside a language-runtime entry, as main does
# (__kandelo_main_entry in src/env/__libc_start_main.c). The default runs the
# routine and exits the thread; the SDK's C++ runtime glue
# (libc/glue/cxxrt_entry.cpp) overrides it to call std::terminate for a C++
# exception that no handler caught. The bodies that call the start routine
# stay in pthread_create.c, the file whose functions
# crates/fork-instrument/src/facts/side.rs declares as the thread registry's
# dispatch sites.
python3 - "$MUSL_DIR/src/thread/pthread_create.c" <<'PY'
from pathlib import Path
import sys

path = Path(sys.argv[1])
text = path.read_text()

replacements = [
    (
        "static int start(void *p)\n{",
        """/* Kandelo: run a thread's start routine and exit the thread. Not
 * inlined, so each start-routine call has one dispatch site. */
__attribute__((noinline))
_Noreturn void __kandelo_run_pthread(void *(*start)(void *), void *arg)
{
\t__pthread_exit(start(arg));
}

__attribute__((noinline))
_Noreturn void __kandelo_run_thrd(int (*start)(void *), void *arg)
{
\t__pthread_exit((void *)(uintptr_t)start(arg));
}

/* Kandelo: the thread's language-runtime entry; see build-musl.sh. */
weak _Noreturn void __kandelo_pthread_entry(void *(*start)(void *), void *arg)
{
\t__kandelo_run_pthread(start, arg);
}

weak _Noreturn void __kandelo_thrd_entry(int (*start)(void *), void *arg)
{
\t__kandelo_run_thrd(start, arg);
}

extern void __kandelo_note_thread_stack(void);

static int start(void *p)
{""",
    ),
    (
        "\t__pthread_exit(args->start_func(args->start_arg));\n",
        "\t__kandelo_pthread_entry(args->start_func, args->start_arg);\n",
    ),
    (
        "\t__pthread_exit((void *)(uintptr_t)start(args->start_arg));\n",
        "\t__kandelo_thrd_entry(start, args->start_arg);\n",
    ),
    (
        "static int start(void *p)\n{\n\tstruct start_args *args = p;\n\tint state = args->control;",
        "static int start(void *p)\n{\n\tstruct start_args *args = p;\n\t__kandelo_note_thread_stack();\n\tint state = args->control;",
    ),
    (
        "static int start_c11(void *p)\n{\n\tstruct start_args *args = p;\n\tint (*start)(void*) = (int(*)(void*)) args->start_func;",
        "static int start_c11(void *p)\n{\n\tstruct start_args *args = p;\n\t__kandelo_note_thread_stack();\n\tint (*start)(void*) = (int(*)(void*)) args->start_func;",
    ),
    # Give back the thread's free memory (src/malloc/mallocng/thread_cache.h).
    (
        "\t__pthread_tsd_run_dtors();\n",
        "\t__pthread_tsd_run_dtors();\n\t__malloc_thread_exit();\n",
    ),
    (
        "_Noreturn void __pthread_exit(void *result)\n{",
        """static void no_thread_cache(void) {}
weak_alias(no_thread_cache, __malloc_thread_exit);
void __malloc_thread_exit(void);

_Noreturn void __pthread_exit(void *result)\n{""",
    ),
]
for upstream, kandelo in replacements:
    if text.count(upstream) != 1:
        raise SystemExit(f"build-musl: could not patch pthread_create.c pattern: {upstream.splitlines()[0]!r}")
    text = text.replace(upstream, kandelo, 1)

path.write_text(text)
PY

# malloc and free are in src/malloc/mallocng/thread_cache.h, which keeps free
# memory for each thread and gets it from upstream's functions. It becomes a
# part of malloc.c, so that no program gets one without the other.
sed -i.orig 's/^void \*malloc(size_t n)$/hidden void *__malloc_shared(size_t n)/' "$MUSL_DIR/src/malloc/mallocng/malloc.c"
sed -i.orig 's/^void free(void \*p)$/hidden void __free_shared(void *p)/' "$MUSL_DIR/src/malloc/mallocng/free.c"
if ! grep -q '^hidden void \*__malloc_shared' "$MUSL_DIR/src/malloc/mallocng/malloc.c" ||
    ! grep -q '^hidden void __free_shared' "$MUSL_DIR/src/malloc/mallocng/free.c"; then
    echo "build-musl: could not rename mallocng's malloc and free" >&2
    exit 1
fi
printf '\n#include "thread_cache.h"\n' >> "$MUSL_DIR/src/malloc/mallocng/malloc.c"
# The thread's cache. struct pthread is private to libc, so ABI_LIBC_STATE below
# changes with it.
sed -i.orig 's/^\tvoid \*stdio_locks;$/&\n\tstruct cache *malloc_cache;/' "$MUSL_DIR/src/internal/pthread_impl.h"
if ! grep -q '^	struct cache \*malloc_cache;$' "$MUSL_DIR/src/internal/pthread_impl.h"; then
    echo "build-musl: could not add the malloc cache to struct pthread" >&2
    exit 1
fi

# Call the .fini_array functions through the type exit.c declares for them.
# WHY: upstream writes the call with the unprototyped type `void (*)()`,
# where the SDK's compiler plugin tests the function's type first
# (docs/sdk-workarounds.md, `unprototyped-call`). Every
# program links exit.o, so every program would carry a test it never needs.
python3 - "$MUSL_DIR/src/exit/exit.c" <<'PY'
from pathlib import Path
import sys

path = Path(sys.argv[1])
text = path.read_text()
upstream = "(*(void (**)())(a-sizeof(void(*)())))();"
if text.count(upstream) != 1:
    raise SystemExit("build-musl: could not patch exit.c: .fini_array call not found")
path.write_text(text.replace(upstream, "(*(void (**)(void))(a-sizeof(void(*)())))();"))
PY

# Copy CRT overlay (e.g., Wasm-specific crt1.c with proper main signature)
if [ -d "$OVERLAY_DIR/crt" ]; then
    cp -r "$OVERLAY_DIR/crt/"* "$MUSL_DIR/crt/"
fi

# ---------------------------------------------------------------
# 2. Write config.mak
# ---------------------------------------------------------------
echo "==> Writing config.mak..."
# -fvisibility=default: musl's public interface has default visibility, as
# on every Unix, and its internals are marked hidden in its own sources.
# Clang's WebAssembly default is hidden, which kept a plugin host's
# -rdynamic from exporting the libc functions its modules call. The static
# library's code is the same either way.
cat > "$MUSL_DIR/config.mak" << EOF
ARCH = $ARCH
srcdir = .
prefix = $SYSROOT
CC = $CC --target=$TARGET
AR = $AR
RANLIB = $RANLIB
CFLAGS = -O2 -matomics -mbulk-memory -mexception-handling -mllvm -wasm-enable-sjlj -mllvm -wasm-use-legacy-eh=false $RED_ZONE_FLAGS -fno-trapping-math -fvisibility=default $CALLTYPES_FLAGS
CFLAGS_AUTO =
LDFLAGS_AUTO =
LIBCC =
# We only want the static library, not shared or tools
SHARED_LIBS =
ALL_LIBS = \$(CRT_LIBS) \$(STATIC_LIBS) \$(EMPTY_LIBS)
ALL_TOOLS =
EOF

# ---------------------------------------------------------------
# 3. Clean previous build
# ---------------------------------------------------------------
echo "==> Cleaning previous build..."
cd "$MUSL_DIR"
make clean 2>/dev/null || true

# Name the libc that a program contains. libc.so works on the state of the
# program's libc, so both must lay out these structures of musl alike.
# __kandelo_libc_<hash of their layouts> is defined by the static libc and
# needed by libc.so, which therefore cannot be loaded into a program with
# another libc (libc/glue/dlopen.c reports that).
# WHY layouts: a hash of the headers themselves changed with every new
# declaration, and each time all existing programs lost libc.so.
make obj/include/bits/alltypes.h obj/include/bits/syscall.h >/dev/null
LIBC_STATE="$("$CC" --target="$TARGET" -std=c99 -nostdinc -D_XOPEN_SOURCE=700 -fsyntax-only -Wno-everything \
    -Xclang -fdump-record-layouts -Iarch/"$ARCH" -Iarch/generic -Iobj/src/internal -Isrc/include \
    -Isrc/internal -Iobj/include -Iinclude -x c - <<'EOF' | python3 -c '
import hashlib, re, sys
text = re.sub(r" at [^)\n]*:\d+:\d+\)", ")", sys.stdin.read() + "\n")
layouts = dict(re.findall(r"\*\*\* Dumping AST Record Layout\n +0 \| struct (\w+)\n(.*?\n)\n", text, re.S))
state = "".join(f"{name}\n{layouts[name]}" for name in sys.argv[1:])
print(hashlib.sha256(state.encode()).hexdigest()[:16])
' __libc __locale_struct __locale_map tls_module __pthread _IO_FILE
#include "locale_impl.h"
#include "pthread_impl.h"
#include "stdio_impl.h"
int sizes[] = {sizeof(struct __libc), sizeof(struct __locale_struct), sizeof(struct __locale_map),
    sizeof(struct tls_module), sizeof(struct pthread), sizeof(FILE)};
EOF
)"
# Programs of one ABI must keep working with a newer libc.so. A change here
# therefore needs a new ABI version, and then this line.
ABI_LIBC_STATE="57 e9b1610f2dce7831"
ABI_VERSION="$(sed -nE 's/^pub const ABI_VERSION: u32 = ([0-9]+);$/\1/p' "$REPO_ROOT/crates/program-abi/src/lib.rs")"
if [ "$ARCH" = wasm32-kandelo ] && [ "$ABI_VERSION $LIBC_STATE" != "$ABI_LIBC_STATE" ]; then
    echo "The libc's structures are \"$ABI_VERSION $LIBC_STATE\", expected \"$ABI_LIBC_STATE\" (ABI version, layouts)." >&2
    echo "With other layouts, existing programs cannot use libc.so. Keep them, or bump ABI_VERSION." >&2
    echo "After a bump, set ABI_LIBC_STATE in scripts/build-musl.sh." >&2
    exit 1
fi
cat >> src/internal/libc.c <<EOF

#ifdef __PIC__
extern const char __kandelo_libc_$LIBC_STATE[];
const char *const __kandelo_libc_needed = __kandelo_libc_$LIBC_STATE;
#else
const char __kandelo_libc_$LIBC_STATE[1] = {0};
#endif
EOF

# ---------------------------------------------------------------
# 4. Build musl
# ---------------------------------------------------------------
NJOBS=$(sysctl -n hw.ncpu 2>/dev/null || echo 4)

if [ -n "$SHARED_OBJECTS" ]; then
    # A hidden variable has a fixed place in the module that defines it, and a
    # function in the program would not see libc.so's. With default visibility
    # every variable is reached through a slot that the loader fills, so that
    # libc.so uses the program's copy where the program has one.
    sed -i.orig 's/^#define hidden .*/#define hidden/' src/include/features.h
    grep -rlE '__attribute__\(\(_*visibility_*\("hidden"\)\)\)' src arch | \
        xargs sed -i.orig -E 's/__attribute__\(\(_*visibility_*\("hidden"\)\)\)//g'
    echo ".PHONY: shared-objects
shared-objects: \$(LOBJS)" >> config.mak
    make -j"$NJOBS" shared-objects > "$BUILD_ROOT/build.log" 2>&1 || {
        cat "$BUILD_ROOT/build.log" >&2
        exit 1
    }
    rm -rf "$SHARED_OBJECTS/obj"
    mv obj "$SHARED_OBJECTS/obj"
    exit 0
fi

echo "==> Building musl (pass 1: discover failures)..."

# First, try a full build and capture failures
set +e
make -j"$NJOBS" 2>&1 | tee "$BUILD_ROOT/build.log"
BUILD_RC=${PIPESTATUS[0]}
set -e

if [ $BUILD_RC -ne 0 ]; then
    echo ""
    echo "==> Build had errors. Analyzing failures..."
    # Extract failing source files from the log
    grep -oE 'obj/[^ ]+\.o' "$BUILD_ROOT/build.log" | sort -u | head -40
    echo ""
    echo "==> See this command's log for full output"
    exit 1
fi

# ---------------------------------------------------------------
# 5. Install to sysroot
# ---------------------------------------------------------------
echo "==> Installing to sysroot..."
rm -rf "$SYSROOT"
make install

# ---------------------------------------------------------------
# 6. Build __main_void wrapper and add to libc.a
# ---------------------------------------------------------------
# WHY relative source paths (here and in steps 7-8): the calltypes plugin
# records each object's source path in its `kandelo.calltypes` section, and
# fork instrumentation hashes the whole linked input module (sections it
# later strips included) into code it emits. An absolute path would put this
# checkout's location into every program that links the object, so two
# worktrees building the same cache key would publish different bytes. The
# overlay was copied into "$MUSL_DIR" (the cwd) in step 1, and musl's own
# make already compiles every other object by its relative path.
echo "==> Building __main_void wrapper..."
"$CC" --target=$TARGET -O2 $RED_ZONE_FLAGS $CALLTYPES_FLAGS -c \
    "src/env/__main_void.c" \
    -o "$SYSROOT/lib/__main_void.o"
"$AR" rcs "$SYSROOT/lib/libc.a" "$SYSROOT/lib/__main_void.o"

# The void main() adapter is a SEPARATE archive member so it is pulled only
# when __main_void is undefined (a non-standard `void main()`), keeping its
# void-typed `main` reference out of every int-main program's link.
"$CC" --target=$TARGET -O2 $RED_ZONE_FLAGS -c \
    "$OVERLAY_DIR/src/env/__main_void_adapter.c" \
    -o "$SYSROOT/lib/__main_void_adapter.o"
"$AR" rcs "$SYSROOT/lib/libc.a" "$SYSROOT/lib/__main_void_adapter.o"

# ---------------------------------------------------------------
# 7. Build setjmp runtime (requires -fwasm-exceptions for __builtin_wasm_throw)
# ---------------------------------------------------------------
echo "==> Building setjmp runtime..."
# Default visibility, as in config.mak: libraries call these, and use the
# program's.
"$CC" --target=$TARGET -O2 $RED_ZONE_FLAGS $CALLTYPES_FLAGS \
    -fwasm-exceptions -matomics -mbulk-memory -fvisibility=default \
    -I"$SYSROOT/include" \
    -c "src/setjmp/$SETJMP_DIR/rt.c" \
    -o "$SYSROOT/lib/wasm_setjmp_rt.o"
"$AR" rcs "$SYSROOT/lib/libc.a" "$SYSROOT/lib/wasm_setjmp_rt.o"

# ---------------------------------------------------------------
# 8. Build sigsetjmp helpers and add to libc.a
# ---------------------------------------------------------------
echo "==> Building sigsetjmp helpers..."
"$CC" --target=$TARGET -O2 $RED_ZONE_FLAGS $CALLTYPES_FLAGS \
    -matomics -mbulk-memory -fvisibility=default \
    -I"$SYSROOT/include" \
    -c "src/signal/$SIGSETJMP_DIR/sigsetjmp.c" \
    -o "$SYSROOT/lib/sigsetjmp_helpers.o"
"$AR" rcs "$SYSROOT/lib/libc.a" "$SYSROOT/lib/sigsetjmp_helpers.o"

# ---------------------------------------------------------------
# 8b. Build the opt-in ucontext stand-ins (NOT part of libc.a)
# ---------------------------------------------------------------
# ucontext is unsupported, so by default a program that calls it fails to
# link. Packages that reference ucontext without depending on it opt in with
# -lkandelo-ucontext-unsupported; see the source for why these abort instead
# of returning an error.
echo "==> Building opt-in ucontext stand-ins..."
"$CC" --target=$TARGET -O2 $RED_ZONE_FLAGS \
    -matomics -mbulk-memory \
    -I"$SYSROOT/include" \
    -c "$REPO_ROOT/libc/glue/ucontext_unsupported.c" \
    -o "$SYSROOT/lib/ucontext_unsupported.o"
rm -f "$SYSROOT/lib/libkandelo-ucontext-unsupported.a"
"$AR" rcs "$SYSROOT/lib/libkandelo-ucontext-unsupported.a" "$SYSROOT/lib/ucontext_unsupported.o"
rm -f "$SYSROOT/lib/ucontext_unsupported.o"

# ---------------------------------------------------------------
# 8b'. Build the opt-in mprotect (NOT part of libc.a)
# ---------------------------------------------------------------
# Wasm cannot enforce page protection, so libc.a defines no public mprotect
# and a program that calls it fails to link. Software that only makes memory
# accessible opts in with -lkandelo-mprotect, whose mprotect() refuses
# requests that would remove access with ENOTSUP; see the source. Two
# members: the policy-driven implementation, and the truthful mprotect()
# over it. A link that declares the mprotect fiction gets a generated
# mprotect() from the SDK driver instead of the second member. -fPIC lets a
# shared library that calls mprotect() link it too.
echo "==> Building opt-in mprotect..."
for member in kandelo_mprotect_policy kandelo_mprotect; do
    "$CC" --target=$TARGET -O2 -fPIC $RED_ZONE_FLAGS \
        -matomics -mbulk-memory \
        -I"$SYSROOT/include" \
        -c "$REPO_ROOT/libc/glue/$member.c" \
        -o "$SYSROOT/lib/$member.o"
done
rm -f "$SYSROOT/lib/libkandelo-mprotect.a"
"$AR" rcs "$SYSROOT/lib/libkandelo-mprotect.a" \
    "$SYSROOT/lib/kandelo_mprotect_policy.o" "$SYSROOT/lib/kandelo_mprotect.o"
rm -f "$SYSROOT/lib/kandelo_mprotect_policy.o" "$SYSROOT/lib/kandelo_mprotect.o"

# ---------------------------------------------------------------
# 8c. Private kernel-owned device runtime (pulled only when referenced)
# ---------------------------------------------------------------
# Keep one nonce/receipt implementation across EGL and GBM. Separate archive
# membership avoids a graphics hook or initialization cost in other programs.
echo "==> Building kernel-owned device resource runtime..."
# Like musl's overlay objects, this member must name a stable relative source
# in calltypes metadata. Compile a private staged copy: an absolute checkout
# path would give one shared cache key different bytes in different worktrees.
mkdir -p src/kandelo
cp "$REPO_ROOT/libc/glue/drm_owned.c" "$REPO_ROOT/libc/glue/drm_owned.h" src/kandelo/
"$CC" --target=$TARGET -O2 $RED_ZONE_FLAGS $CALLTYPES_FLAGS \
    -matomics -mbulk-memory \
    -I"$SYSROOT/include" \
    -c "src/kandelo/drm_owned.c" \
    -o "$SYSROOT/lib/drm_owned.o"
"$AR" rcs "$SYSROOT/lib/libc.a" "$SYSROOT/lib/drm_owned.o"
rm -f "$SYSROOT/lib/drm_owned.o"

# ---------------------------------------------------------------
# 9. Install override headers
# ---------------------------------------------------------------
echo "==> Installing override headers..."
bash "$REPO_ROOT/scripts/install-overlay-headers.sh" "$SYSROOT"

# A sysroot object that names this checkout makes every program linking it
# depend on where the checkout lives (see step 6). Fail here rather than as
# a cache-winner mismatch between two worktrees hours later.
if LC_ALL=C grep -rlaF "$REPO_ROOT" "$SYSROOT/lib" >&2; then
    echo "ERROR: the sysroot objects above embed the checkout path $REPO_ROOT" >&2
    exit 1
fi

# Do not label an output current if its sources changed during compilation.
if [ "$INPUT_HASH" != "$(kandelo_musl_input_hash "$REPO_ROOT" "$ARCH" "$CC" "$CALLTYPES_PLUGIN")" ]; then
    echo "ERROR: musl inputs changed during the build; not publishing" >&2
    exit 1
fi
node "$REPO_ROOT/scripts/musl-output-state.mjs" write "$SYSROOT" > "$SYSROOT/.kandelo-musl.outputs.json"
write_build_stamp "$SYSROOT/.kandelo-musl.input-hash" "$INPUT_HASH"
kandelo_musl_is_current "$SYSROOT" "$INPUT_HASH" || {
    echo "ERROR: musl build did not produce a complete sysroot" >&2
    exit 1
}
# Stage and validate all core files before replacing the previous SDK. Failed
# compilation leaves it intact; EXIT cleanup restores it if publication fails.
if [ -e "$FINAL_SYSROOT" ]; then
    mv "$FINAL_SYSROOT" "$BUILD_ROOT/previous"
fi
mv "$SYSROOT" "$FINAL_SYSROOT"
SYSROOT="$FINAL_SYSROOT"

# ---------------------------------------------------------------
# 10. Install the GL driver and the platform DRI libraries
# ---------------------------------------------------------------
# The GL driver (libEGL.a, libGLESv2.a) is its own stamped layer, so a
# driver edit rebuilds it without rebuilding libc. Every sysroot user needs
# it for -lEGL -lGLESv2, so it is installed with --core-only too. A
# replaced core has none of its files, and the driver's persistent Cargo
# target directory makes reinstalling it cheap.
bash "$REPO_ROOT/scripts/build-gl-driver.sh" --arch "$ARCH"

if [ "$CORE_ONLY" = 0 ]; then
    echo "==> Building platform graphics stubs..."
    bash "$REPO_ROOT/scripts/build-dri-stubs.sh" --arch "$ARCH"
fi

# ---------------------------------------------------------------
# 11. Postcondition: do not announce a sysroot this script did not produce
# ---------------------------------------------------------------
# WHY: this script's tail used to end with
#   ls -la "$SYSROOT/lib/libc.a" || echo "    WARNING: libc.a not found!"
# which printed a warning and exited 0 -- the other half of the silent-success
# defect the precondition block above closed. Preconditions became truthful,
# but the postcondition still allowed "musl build complete!" over an absent
# libc.a, and callers keyed on this script's exit status.
#
# An incomplete sysroot does not announce itself; it surfaces much later, in an
# unrelated package, as an error naming neither this script nor the sysroot.
# The recorded instance is `tar/wasm32` failing with
# `gnu/readdir.c:38: incomplete definition of type 'DIR'`. Nothing is wrong
# with `DIR` there -- it is the POSIX-correct opaque `struct __dirstream`,
# exactly as upstream musl declares it, and Kandelo's overlay declares it the
# same way. `gnu/readdir.c` is gnulib's *replacement* readdir: gnulib compiles
# it only when its configure probe concluded the C library has no `readdir` at
# all, and it dereferences a `DIR` that only gnulib's own `dirent-private.h`
# defines (under `GNULIB_defined_DIR`, which gnulib sets only when it is also
# replacing `opendir`/`closedir`). A probe reaches that conclusion by failing
# to compile or link against the sysroot. So the tar error was a truthful
# report of a broken sysroot wearing a package's clothes, and the layer that
# owed the fix was this script -- not the overlay, and not a tar patch.
#
# See `bootstrap_sysroot_step` in tools/xtask/src/local_build.rs: it treats a
# present `lib/libc.a` as "sysroot exists" and only resyncs headers thereafter,
# so a libc.a that never appeared must fail here rather than be re-observed as
# a missing-sysroot error somewhere else.
if [ ! -s "$SYSROOT/lib/libc.a" ]; then
    echo "Error: the musl build did not produce $SYSROOT/lib/libc.a." >&2
    echo "       This sysroot is INCOMPLETE. Package builds that configure" >&2
    echo "       against it will conclude the C library is missing functions it" >&2
    echo "       should have, and will fail with errors naming their own sources" >&2
    echo "       rather than this script." >&2
    exit 1
fi

# Presence is not completeness. A truncated or partially-archived libc.a is
# non-empty, so the check above passes and the failure re-emerges later as a
# configure probe concluding some function is missing -- which is exactly the
# `gnu/readdir.c` instance described above. The probes that matter link
# against the sysroot, so the postcondition does too.
missing_members=""
for member in readdir.o opendir.o closedir.o __main_void.o; do
    "$AR" t "$SYSROOT/lib/libc.a" "$member" >/dev/null 2>&1 ||
        missing_members="$missing_members $member"
done
if [ -n "$missing_members" ]; then
    echo "Error: $SYSROOT/lib/libc.a is missing expected members:$missing_members" >&2
    echo "       The archive exists but is incomplete. A package configuring" >&2
    echo "       against this sysroot will conclude the C library lacks those" >&2
    echo "       functions and fail while naming its own sources." >&2
    exit 1
fi

# The decisive check: compile a program against these headers that uses the
# exact surface whose absence produced the recorded failure.
#
# WHY compile and not link: the recorded failure IS a compile error --
# `incomplete definition of type 'DIR'` -- because a configure probe that
# cannot see a complete `DIR` concludes the C library has no `readdir` and
# compiles gnulib's replacement. Linking here would additionally require the
# SDK's `libclang_rt.builtins.a` search flags, which this script does not
# otherwise need; coupling to them would make this gate fail spuriously on a
# perfectly good sysroot, which is worse than not gating at all. Truncation is
# covered by the member check above, which reads the archive itself.
# WHY: the existing EXIT trap owns private-tree removal and sysroot rollback.
# Keep the probe inside that tree instead of replacing its cleanup trap.
probe_dir="$(mktemp -d "$BUILD_ROOT/probe.XXXXXX")"
cat >"$probe_dir/probe.c" <<'PROBE'
#include <dirent.h>
/* WHY <stddef.h>: POSIX requires <dirent.h> to declare DIR, opendir, readdir,
   closedir and struct dirent -- it does NOT require it to define NULL. Relying
   on a transitive definition made this probe fail against a perfectly correct
   sysroot and then blame the sysroot, which is exactly the failure this whole
   postcondition exists to prevent. It happened to pass where it was written
   because that sysroot's headers pulled NULL in by accident. */
#include <stddef.h>

int main(void) {
    DIR *d = opendir(".");
    if (d == NULL) return 0;
    struct dirent *e = readdir(d);
    closedir(d);
    return e == NULL ? 0 : 1;
}
PROBE
if ! "$CC" --target=$TARGET --sysroot="$SYSROOT" -O0 -c \
        "$probe_dir/probe.c" -o "$probe_dir/probe.o" \
        >"$probe_dir/probe.log" 2>&1; then
    echo "Error: the freshly built sysroot cannot compile a program that uses" >&2
    echo "       opendir/readdir/closedir." >&2
    echo "       $SYSROOT is INCOMPLETE even though lib/libc.a exists." >&2
    echo "       This is the failure that otherwise surfaces later as an" >&2
    echo "       unrelated package's error -- the recorded instance being" >&2
    echo "       tar/wasm32's 'gnu/readdir.c:38: incomplete definition of" >&2
    echo "       type DIR', which is gnulib's replacement readdir compiled" >&2
    echo "       only because its probe failed against a sysroot like this." >&2
    echo "" >&2
    sed 's/^/       /' "$probe_dir/probe.log" >&2
    exit 1
fi

echo ""
echo "==> musl build complete!"
echo "    Sysroot: $SYSROOT"
echo "    libc.a:  $SYSROOT/lib/libc.a"
ls -la "$SYSROOT/lib/libc.a"
