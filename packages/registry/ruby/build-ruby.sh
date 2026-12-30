#!/usr/bin/env bash
set -euo pipefail

# Build Ruby (the version in package.toml) for Kandelo.
#
# Two-phase build:
#   1. Host-native miniruby (generates C source files during cross-compilation)
#   2. Cross-compile Ruby for wasm32 using the SDK toolchain
#
# Output: packages/registry/ruby/bin/ruby.wasm and ruby-runtime.zip for a
# direct build, or KANDELO_DEP_OUT_DIR for a resolver/Formula build.
#
# Prerequisites:
#   - bash build.sh (kernel + sysroot)
#   - zlib and OpenSSL built (resolved if missing)
# The SDK toolchain is activated automatically via sdk/activate.sh below.

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
source "$REPO_ROOT/scripts/package-build-roots.sh"
kandelo_package_load_source_metadata "$SCRIPT_DIR"
source "$REPO_ROOT/sdk/activate.sh"
RUBY_VERSION="$KANDELO_DEP_VERSION"
WORK_DIR="${KANDELO_DEP_WORK_DIR:-$SCRIPT_DIR}"
SRC_DIR="$WORK_DIR/ruby-src"
SOURCE_MARKER="$SRC_DIR/.kandelo-ruby-version"
HOST_BUILD_DIR="$WORK_DIR/ruby-host-build"
CROSS_BUILD_DIR="$WORK_DIR/ruby-cross-build"
INSTALL_DIR="$WORK_DIR/ruby-install"
BIN_DIR="$WORK_DIR/bin"
RUNTIME_ZIP="$BIN_DIR/ruby-runtime.zip"
mkdir -p "$WORK_DIR"
# Worktree-local SDK on PATH (no global npm link required).
# shellcheck source=/dev/null

RUBY_MAJOR_MINOR="$(echo "$RUBY_VERSION" | cut -d. -f1-2)"
SOURCE_URL="$KANDELO_DEP_SOURCE_URL"
SOURCE_SHA256="$KANDELO_DEP_SOURCE_SHA256"
PACKAGE_NAME="${KANDELO_DEP_NAME:-ruby}"
GUEST_PREFIX="${KANDELO_DEP_GUEST_PREFIX-/usr}"
# Bump this when a source-tree port edit changes. In particular, this keeps a
# developer work directory that contains the retired #1166 process.c patch
# from being reused after the recipe returns to upstream CRuby's exec path.
EXPECTED_SOURCE_MARKER="$RUBY_VERSION kandelo-port-14-upstream-vfork"

validate_guest_prefix() {
    local value="$1"
    if [[ ! "$value" =~ ^/([A-Za-z0-9._@%+=:-]+/)*[A-Za-z0-9._@%+=:-]+$ ]]; then
        echo "ERROR: KANDELO_DEP_GUEST_PREFIX must be a safe absolute guest path: $value" >&2
        exit 2
    fi
    if [[ "/${value#/}/" == *'/../'* || "/${value#/}/" == *'/./'* || \
          "/${value#/}/" == *'//'* ]]; then
        echo "ERROR: KANDELO_DEP_GUEST_PREFIX must be normalized: $value" >&2
        exit 2
    fi
}

validate_guest_prefix "$GUEST_PREFIX"
# Explicit env wins; else the in-tree sysroot. Package builds expose the reviewed
# checkout and sysroot read-only, so a Formula build augments a private copy
# with Ruby's libyaml and compatibility headers instead of mutating its trusted
# inputs. Direct developer builds retain the historical in-tree sysroot.
SOURCE_SYSROOT="${KANDELO_SYSROOT:-$REPO_ROOT/sysroot}"

if ! command -v wasm32-kandelo-cc &>/dev/null; then
    echo "ERROR: wasm32-kandelo-cc not found after sourcing sdk/activate.sh." >&2
    exit 1
fi

if [ ! -f "$SOURCE_SYSROOT/lib/libc.a" ]; then
    echo "ERROR: sysroot not found at $SOURCE_SYSROOT. Run: bash build.sh" >&2
    exit 1
fi

SYSROOT="$SOURCE_SYSROOT"
if [ -n "${KANDELO_DEP_WORK_DIR:-}" ]; then
    SYSROOT="$(mktemp -d "$WORK_DIR/kandelo-ruby-sysroot.XXXXXX")"
    cp -a "$SOURCE_SYSROOT/." "$SYSROOT/"
    # A resolver/Formula caller owns the declared output directory; it must not
    # write a second copy into the protected checkout's local-binaries mirror.
    if [ -n "${KANDELO_DEP_OUT_DIR:-}" ]; then
        export KANDELO_INSTALL_LOCAL_MIRROR=0
        # Ruby is already instrumented below. Make the guard policy explicit so
        # sealed installation does not need Cargo to rediscover package metadata.
        export KANDELO_INSTALL_FORK_INSTRUMENTATION=auto
    fi
fi
export KANDELO_SYSROOT="$SYSROOT"

if [ -d "$SRC_DIR" ] && [ "$(cat "$SOURCE_MARKER" 2>/dev/null || true)" != "$EXPECTED_SOURCE_MARKER" ]; then
    echo "==> Existing Ruby source is not the selected $RUBY_VERSION port revision; cleaning Ruby build directories..."
    rm -rf "$SRC_DIR" "$HOST_BUILD_DIR" "$CROSS_BUILD_DIR" "$INSTALL_DIR" "$BIN_DIR"
fi

if [ -x "$HOST_BUILD_DIR/miniruby" ]; then
    HOST_RUBY_VERSION="$("$HOST_BUILD_DIR/miniruby" -e 'print RUBY_VERSION' 2>/dev/null || true)"
    if [ "$HOST_RUBY_VERSION" != "$RUBY_VERSION" ]; then
        echo "==> Existing host miniruby is $HOST_RUBY_VERSION, expected $RUBY_VERSION; rebuilding..."
        rm -rf "$HOST_BUILD_DIR"
    fi
fi

# --- Resolve target libraries via the dep cache ---
# Env-var short-circuit lets an outer resolver run pass the prefix
# through without re-invoking cargo.
HOST_TARGET="$(rustc -vV | awk '/^host/ {print $2}')"
resolve_dep() {
    local name="$1"
    (cd "$REPO_ROOT" && cargo run -p xtask --target "$HOST_TARGET" --quiet -- build-deps resolve "$name")
}

ZLIB_PREFIX="${KANDELO_DEP_ZLIB_DIR:-}"
if [ -z "$ZLIB_PREFIX" ]; then
    echo "==> Resolving zlib via cargo xtask build-deps..."
    ZLIB_PREFIX="$(resolve_dep zlib)"
fi
if [ ! -f "$ZLIB_PREFIX/lib/libz.a" ]; then
    echo "ERROR: zlib resolve returned '$ZLIB_PREFIX' but libz.a missing" >&2
    exit 1
fi
echo "==> zlib at $ZLIB_PREFIX"

OPENSSL_PREFIX="${KANDELO_DEP_OPENSSL_DIR:-}"
if [ -z "$OPENSSL_PREFIX" ]; then
    echo "==> Resolving OpenSSL via cargo xtask build-deps..."
    OPENSSL_PREFIX="$(resolve_dep openssl)"
fi
if [ ! -f "$OPENSSL_PREFIX/lib/libssl.a" ] || [ ! -f "$OPENSSL_PREFIX/lib/libcrypto.a" ]; then
    echo "ERROR: openssl resolve returned '$OPENSSL_PREFIX' without libssl.a and libcrypto.a" >&2
    exit 1
fi
echo "==> OpenSSL at $OPENSSL_PREFIX"

# Build libyaml from its declared source dependency (psych/YAML).
LIBYAML_DIR="$WORK_DIR/libyaml-install"
LIBYAML_SRC="$WORK_DIR/libyaml-src"
kandelo_package_stage_source_dependency libyaml-source "$LIBYAML_SRC" "$WORK_DIR"
{
    echo "==> Building libyaml for wasm32..."
    cd "$LIBYAML_SRC"
    wasm32-kandelo-configure --prefix="$LIBYAML_DIR" --disable-shared --enable-static
    make -j"$(sysctl -n hw.ncpu 2>/dev/null || nproc)"
    make install
    cd "$REPO_ROOT"
    echo "==> libyaml built"
}

# Install libyaml into sysroot
cp "$LIBYAML_DIR/include/yaml.h" "$SYSROOT/include/"
cp "$LIBYAML_DIR/lib/libyaml.a" "$SYSROOT/lib/"
mkdir -p "$SYSROOT/lib/pkgconfig"
if [ -f "$LIBYAML_DIR/lib/pkgconfig/yaml-0.1.pc" ]; then
    sed "s|^prefix=.*|prefix=$SYSROOT|" "$LIBYAML_DIR/lib/pkgconfig/yaml-0.1.pc" \
        > "$SYSROOT/lib/pkgconfig/yaml-0.1.pc"
fi

# Ensure WASI stub libraries exist (Ruby's wasi detection injects -lwasi-emulated-*)
for lib in libwasi-emulated-signal.a libwasi-emulated-getpid.a libwasi-emulated-process-clocks.a libwasi-emulated-mman.a; do
    if [ ! -f "$SYSROOT/lib/$lib" ]; then
        wasm32-kandelo-ar rcs "$SYSROOT/lib/$lib"
    fi
done

# --- Download Ruby source ---
kandelo_package_stage_primary_source ruby "$SRC_DIR" "$WORK_DIR"

printf '%s\n' "$EXPECTED_SOURCE_MARKER" > "$SOURCE_MARKER"

# ─── Source patches for wasm32-kandelo ──────────────────────────────────
# thread_none.c: missing thread_sched_atfork stub (called by thread.c unconditionally)
if ! grep -q 'thread_sched_atfork' "$SRC_DIR/thread_none.c"; then
    echo "==> Patching thread_none.c: adding thread_sched_atfork stub..."
    sed -i.bak '/^#define thread_sched_to_dead/a\
\
static void\
thread_sched_atfork(struct rb_thread_sched *sched)\
{\
}' "$SRC_DIR/thread_none.c"
    rm -f "$SRC_DIR/thread_none.c.bak"
fi

# Ruby's fork path takes a fork lock even when configured with --with-thread=none.
# In the single-threaded thread_none backend these hooks must be no-ops.
if ! grep -q 'rb_thread_acquire_fork_lock' "$SRC_DIR/thread_none.c"; then
    echo "==> Patching thread_none.c: adding fork lock no-op stubs..."
    perl -0pi -e 's/\nvoid\nrb_thread_sched_init/\nvoid\nrb_thread_acquire_fork_lock(void)\n{\n}\n\nvoid\nrb_thread_release_fork_lock(void)\n{\n}\n\nvoid\nrb_thread_reset_fork_lock(void)\n{\n}\n\nvoid\nrb_thread_sched_init/' "$SRC_DIR/thread_none.c"
fi

# wasm/machine.c: missing <stdint.h> for uint8_t
if ! grep -q '#include <stdint.h>' "$SRC_DIR/wasm/machine.c"; then
    echo "==> Patching wasm/machine.c: adding #include <stdint.h>..."
    sed -i.bak '1i\
#include <stdint.h>' "$SRC_DIR/wasm/machine.c"
    rm -f "$SRC_DIR/wasm/machine.c.bak"
fi

# Ruby's ivar inline caches pack shape id + attr index into uint64_t fields
# inside GC-managed objects that are only VALUE-aligned on wasm32. Wasm allows
# ordinary unaligned loads/stores, but 64-bit atomics trap unless the address is
# 8-byte aligned. Use Ruby's non-atomic fallback semantics for this cache on
# Kandelo and load/store bytewise so the compiler cannot reintroduce an
# alignment-sensitive atomic access.
if ! grep -q 'Kandelo avoids unaligned 64-bit wasm atomics' "$SRC_DIR/ruby_atomic.h"; then
    echo "==> Patching ruby_atomic.h: avoid unaligned 64-bit wasm atomics..."
    python3 - "$SRC_DIR/ruby_atomic.h" <<'PY'
import sys

path = sys.argv[1]
content = open(path, "r", encoding="utf-8").read()

load_old = """#if defined(HAVE_GCC_ATOMIC_BUILTINS_64)
    return __atomic_load_n(value, __ATOMIC_RELAXED);
"""
load_new = """#if defined(RUBY_KANDELO_POSIX)
    /* Kandelo avoids unaligned 64-bit wasm atomics for Ruby inline caches. */
    uint64_t val = 0;
    const volatile unsigned char *bytes = (const volatile unsigned char *)value;
    for (unsigned int i = 0; i < sizeof(val); i++) {
        val |= ((uint64_t)bytes[i]) << (i * 8);
    }
    return val;
#elif defined(HAVE_GCC_ATOMIC_BUILTINS_64)
    return __atomic_load_n(value, __ATOMIC_RELAXED);
"""
store_old = """#if defined(HAVE_GCC_ATOMIC_BUILTINS_64)
    __atomic_store_n(address, value, __ATOMIC_RELAXED);
"""
store_new = """#if defined(RUBY_KANDELO_POSIX)
    /* Kandelo avoids unaligned 64-bit wasm atomics for Ruby inline caches. */
    volatile unsigned char *bytes = (volatile unsigned char *)address;
    for (unsigned int i = 0; i < sizeof(value); i++) {
        bytes[i] = (unsigned char)(value >> (i * 8));
    }
#elif defined(HAVE_GCC_ATOMIC_BUILTINS_64)
    __atomic_store_n(address, value, __ATOMIC_RELAXED);
"""

if load_old not in content:
    raise SystemExit("ruby_atomic.h load pattern not found")
if store_old not in content:
    raise SystemExit("ruby_atomic.h store pattern not found")

content = content.replace(load_old, load_new, 1)
content = content.replace(store_old, store_new, 1)
open(path, "w", encoding="utf-8").write(content)
PY
fi

# Ruby's generic non-Emscripten wasm path assumes its own Asyncify runtime
# imports. Kandelo uses the normal SDK/libc runtime instead, so keep wasm-only
# sizing/platform decisions but route setjmp, VM exception handling, stack
# scanning, and entrypoint startup through the libc/POSIX path.
if ! grep -q 'RUBY_KANDELO_POSIX' "$SRC_DIR/gc.c"; then
    echo "==> Patching Ruby wasm runtime guards for Kandelo POSIX..."
fi
for file in main.c gc.c eval_intern.h include/ruby/ruby.h vm_core.h vm.c; do
    perl -0pi -e 's/defined\(__wasm__\) && !defined\(__EMSCRIPTEN__\)(?: && !defined\(RUBY_KANDELO_POSIX\))*/defined(__wasm__) && !defined(__EMSCRIPTEN__) && !defined(RUBY_KANDELO_POSIX)/g' "$SRC_DIR/$file"
done
perl -0pi -e 's/^#if defined\(__wasm__\)$/#if defined(__wasm__) && !defined(RUBY_KANDELO_POSIX)/mg' "$SRC_DIR/gc.c"
perl -0pi -e 's/^#elif defined\(__wasm__\)$/#elif defined(__wasm__) && !defined(RUBY_KANDELO_POSIX)/mg' "$SRC_DIR/gc.c"

# With sigaltstack, Ruby's fatal-signal handlers (sigsegv, sigbus, sigill,
# sigabrt) take (int, siginfo_t *, void *); its other handlers take (int).
# Natively, ruby_signal() installs both kinds with SA_SIGINFO, since extra
# arguments are harmless there. On wasm it installs both as one-argument
# handlers. A Wasm indirect call checks the signature, so either way one kind
# traps ("null function or function signature mismatch"). Kandelo delivers
# SA_SIGINFO handlers, and a stack-overflow SIGSEGV on the sigaltstack, so give
# each handler the form it was written for.
if ! grep -q 'Kandelo installs each Ruby signal handler' "$SRC_DIR/signal.c"; then
    echo "==> Patching signal.c: SA_SIGINFO only for three-argument handlers..."
    python3 - "$SRC_DIR/signal.c" <<'PY'
import sys

path = sys.argv[1]
content = open(path, "r", encoding="utf-8").read()

decl_old = """
#ifdef POSIX_SIGNAL
static sighandler_t
ruby_signal(int signum, sighandler_t handler)
"""
decl_new = """
#if defined(USE_SIGALTSTACK) && defined(RUBY_KANDELO_POSIX)
static int ruby_kandelo_sigaction_p(sighandler_t handler);
#endif
#ifdef POSIX_SIGNAL
static sighandler_t
ruby_signal(int signum, sighandler_t handler)
"""
install_old = """#else
    sigact.sa_handler = handler;
    sigact.sa_flags = 0;
#endif
"""
install_new = """#elif defined(USE_SIGALTSTACK) && defined(RUBY_KANDELO_POSIX)
    /* Kandelo installs each Ruby signal handler with the signature it has:
     * a Wasm indirect call traps on a mismatch. */
    if (ruby_kandelo_sigaction_p(handler)) {
        sigact.sa_sigaction = (ruby_sigaction_t*)handler;
        sigact.sa_flags = SA_SIGINFO;
    }
    else {
        sigact.sa_handler = handler;
        sigact.sa_flags = 0;
    }
#else
    sigact.sa_handler = handler;
    sigact.sa_flags = 0;
#endif
"""
def_old = """    rb_bug_for_fatal_signal(default_sigill_handler, sig, SIGINFO_CTX, "Illegal instruction" MESSAGE_FAULT_ADDRESS);
}
#endif
"""
def_new = def_old + """
#if defined(USE_SIGALTSTACK) && defined(RUBY_KANDELO_POSIX)
static int
ruby_kandelo_sigaction_p(sighandler_t handler)
{
#ifdef SIGBUS
    if (handler == (sighandler_t)sigbus) return 1;
#endif
#ifdef SIGSEGV
    if (handler == (sighandler_t)sigsegv) return 1;
#endif
#ifdef SIGABRT
    if (handler == (sighandler_t)sigabrt) return 1;
#endif
#ifdef SIGILL
    if (handler == (sighandler_t)sigill) return 1;
#endif
    return 0;
}
#endif
"""

for old, new in ((decl_old, decl_new), (install_old, install_new), (def_old, def_new)):
    if content.count(old) != 1:
        raise SystemExit("signal.c pattern not found exactly once:\n" + old)
    content = content.replace(old, new, 1)
open(path, "w", encoding="utf-8").write(content)
PY
fi

if ! grep -q 'Kandelo initializes Ruby stack roots' "$SRC_DIR/thread_none.c"; then
    echo "==> Patching thread_none.c: Kandelo stack base without Ruby wasm runtime..."
    perl -0pi -e 's/\n#if defined\(RUBY_KANDELO_POSIX\)\nstatic volatile VALUE \*ruby_kandelo_stack_start;\n#endif\n/\n/g' "$SRC_DIR/thread_none.c"
    perl -0pi -e 's/#if defined\(__wasm__\) && !defined\(__EMSCRIPTEN__\)(?: && !defined\(RUBY_KANDELO_POSIX\))?\n# include "wasm\/machine\.h"\n#endif/#if defined(__wasm__) \&\& !defined(__EMSCRIPTEN__) \&\& !defined(RUBY_KANDELO_POSIX)\n# include "wasm\/machine.h"\n#endif/' "$SRC_DIR/thread_none.c"
    perl -0pi -e 's/#if defined\(RUBY_KANDELO_POSIX\)\n    th->ec->machine.stack_start = \(VALUE \*\)ruby_kandelo_stack_start;\n#elif defined\(__wasm__\) && !defined\(__EMSCRIPTEN__\)\n    th->ec->machine.stack_start = \(VALUE \*\)rb_wasm_stack_get_base\(\);\n#endif/#if defined(RUBY_KANDELO_POSIX)\n    \/* Kandelo initializes Ruby stack roots from RUBY_INIT_STACK. *\/\n    th->ec->machine.stack_start = (VALUE *)local_in_parent_frame;\n    th->ec->machine.stack_maxsize = 0;\n#elif defined(__wasm__) \&\& !defined(__EMSCRIPTEN__)\n    th->ec->machine.stack_start = (VALUE *)rb_wasm_stack_get_base();\n#endif/' "$SRC_DIR/thread_none.c"
    perl -0pi -e 's/#if defined\(__wasm__\) && !defined\(__EMSCRIPTEN__\)\n    th->ec->machine.stack_start = \(VALUE \*\)rb_wasm_stack_get_base\(\);\n#endif/#if defined(RUBY_KANDELO_POSIX)\n    \/* Kandelo initializes Ruby stack roots from RUBY_INIT_STACK. *\/\n    th->ec->machine.stack_start = (VALUE *)local_in_parent_frame;\n    th->ec->machine.stack_maxsize = 0;\n#elif defined(__wasm__) \&\& !defined(__EMSCRIPTEN__)\n    th->ec->machine.stack_start = (VALUE *)rb_wasm_stack_get_base();\n#endif/' "$SRC_DIR/thread_none.c"
fi
if ! grep -q 'Kandelo initializes pthread Ruby stack roots' "$SRC_DIR/thread_pthread.c"; then
    echo "==> Patching thread_pthread.c: Kandelo stack base without nonportable pthread stack APIs..."
    perl -0pi -e 's/#else\n        rb_raise\(rb_eNotImpError, "ruby engine can initialize only in the main thread"\);\n#endif/#elif defined(RUBY_KANDELO_POSIX)\n        \/* Kandelo initializes pthread Ruby stack roots from the native thread frame. *\/\n        th->ec->machine.stack_start = (VALUE *)local_in_parent_frame;\n        th->ec->machine.stack_maxsize = 0;\n#else\n        rb_raise(rb_eNotImpError, "ruby engine can initialize only in the main thread");\n#endif/' "$SRC_DIR/thread_pthread.c"
fi

for uri_common in \
    "$SRC_DIR/lib/uri/common.rb" \
    "$SRC_DIR/lib/rubygems/vendor/uri/lib/uri/common.rb" \
    "$SRC_DIR/lib/bundler/vendor/uri/lib/uri/common.rb"; do
    if [ -f "$uri_common" ] && ! grep -q 'Kandelo avoids URI unary fstrings' "$uri_common"; then
        echo "==> Patching ${uri_common#$SRC_DIR/}: avoid Ruby 4 wasm fstring crash in URI tables..."
        perl -0pi -e 's|TBLENCWWWCOMP_ = \{\} # :nodoc:|TBLENCWWWCOMP_ = {} # :nodoc:\n  # Kandelo avoids URI unary fstrings here because Ruby 4.0 wasm builds can mis-handle\n  # byte strings generated after the parser/scheme setup above.|' "$uri_common"
        perl -0pi -e "s|TBLENCWWWCOMP_\\[-i\\.chr\\] = -\\('%%%02X' % i\\)|TBLENCWWWCOMP_[i.chr.freeze] = ('%%%02X' % i).freeze|" "$uri_common"
        perl -0pi -e "s|TBLDECWWWCOMP_\\[-\\('%%%X%X' % \\[h, l\\]\\)\\] = -i\\.chr|TBLDECWWWCOMP_[('%%%X%X' % [h, l]).freeze] = i.chr.freeze|" "$uri_common"
        perl -0pi -e "s|TBLDECWWWCOMP_\\[-\\('%%%x%X' % \\[h, l\\]\\)\\] = -i\\.chr|TBLDECWWWCOMP_[('%%%x%X' % [h, l]).freeze] = i.chr.freeze|" "$uri_common"
        perl -0pi -e "s|TBLDECWWWCOMP_\\[-\\('%%%X%x' % \\[h, l\\]\\)\\] = -i\\.chr|TBLDECWWWCOMP_[('%%%X%x' % [h, l]).freeze] = i.chr.freeze|" "$uri_common"
        perl -0pi -e "s|TBLDECWWWCOMP_\\[-\\('%%%x%x' % \\[h, l\\]\\)\\] = -i\\.chr|TBLDECWWWCOMP_[('%%%x%x' % [h, l]).freeze] = i.chr.freeze|" "$uri_common"
    fi
done

# Ruby's fibers run on the SDK's guest-local continuation provider
# (sdk/kandelo/continuation). Wasm cannot switch stacks, so a fiber is a
# continuation: wasm-fork-instrument rewrites the functions that can be on a
# fiber's stack when it suspends, so they unwind into guest memory and later
# rewind. The provider is a Rust static library, built as LDC's is.
KANDELO_CONTINUATION_DIR="$WORK_DIR/kandelo-continuation"
rm -rf "$KANDELO_CONTINUATION_DIR"
mkdir -p "$KANDELO_CONTINUATION_DIR/include" "$KANDELO_CONTINUATION_DIR/lib"
cp "$REPO_ROOT/sdk/kandelo/continuation/continuation.h" \
    "$KANDELO_CONTINUATION_DIR/include/kandelo-continuation.h"
CARGO_TARGET_DIR="$KANDELO_CONTINUATION_DIR/target" \
    bash "$REPO_ROOT/sdk/kandelo/continuation/build-archive.sh" \
    --out "$KANDELO_CONTINUATION_DIR/lib/libkandelo-continuation.a"

KANDELO_COROUTINE_DIR="$SRC_DIR/coroutine/kandelo"
mkdir -p "$KANDELO_COROUTINE_DIR"
cat > "$KANDELO_COROUTINE_DIR/Context.h" <<'COROEOF'
#ifndef COROUTINE_KANDELO_CONTEXT_H
#define COROUTINE_KANDELO_CONTEXT_H 1

/*
 Fibers on Kandelo's guest-local continuation provider.

 A fiber is a continuation on its fiber-pool stack. A continuation suspends
 only to the context that entered it, while Ruby transfers between any two
 contexts, so each thread's main context runs its fibers: a fiber transfers
 by recording its target and suspending, and the main context enters the
 recorded fiber until one transfers back to it. Ruby's asyncify backend
 (coroutine/asyncify) schedules fibers the same way.
*/

#include <errno.h>
#include <stddef.h>
#include <stdint.h>
#include <kandelo-continuation.h>

#define COROUTINE __attribute__((noreturn)) void
#define COROUTINE_LIMITED_ADDRESS_SPACE

struct coroutine_context;
typedef COROUTINE(* coroutine_start)(struct coroutine_context *from, struct coroutine_context *self);

struct coroutine_context {
    coroutine_start start;
    void *argument;
    struct coroutine_context *from;
    // NULL for a thread's main context.
    struct kandelo_continuation *continuation;
    // The context a suspending fiber transfers to.
    struct coroutine_context *next;
};

void coroutine_kandelo_entry(void *context);

static inline void
coroutine_initialize_main(struct coroutine_context *context)
{
    context->start = NULL;
    context->argument = NULL;
    context->from = NULL;
    context->continuation = NULL;
    context->next = NULL;
}

static inline void
coroutine_initialize(
    struct coroutine_context *context,
    coroutine_start start,
    void *stack,
    size_t size
) {
    // The linear stack pointer must stay 16-byte aligned.
    uintptr_t top = ((uintptr_t)stack + size) & ~(uintptr_t)0xF;
    context->start = start;
    context->argument = NULL;
    context->from = NULL;
    context->next = NULL;
    // If this fails, the first transfer to the context reports ENOMEM.
    context->continuation = kandelo_continuation_create(stack, (void *)top, coroutine_kandelo_entry, context);
}

static inline struct coroutine_context *
coroutine_transfer(struct coroutine_context *current, struct coroutine_context *target)
{
    struct coroutine_context *previous = target->from;
    target->from = current;

    if (current->continuation) {
        current->next = target;
        kandelo_continuation_suspend();
    } else {
        struct coroutine_context *next = target;
        while (next != current) {
            if (!next->continuation) {
                errno = next->start ? ENOMEM : EINVAL;
                target->from = previous;
                return NULL;
            }
            next->next = NULL;
            int status = kandelo_continuation_enter(next->continuation);
            if (status != 1) {
                // A fiber's start function never returns.
                if (status == 0)
                    errno = EINVAL;
                target->from = previous;
                return NULL;
            }
            next = next->next;
        }
    }

    target->from = previous;
    return target;
}

static inline void
coroutine_destroy(struct coroutine_context *context)
{
    if (context->continuation)
        kandelo_continuation_destroy(context->continuation);
    context->continuation = NULL;
    context->start = NULL;
    context->argument = NULL;
    context->from = NULL;
    context->next = NULL;
}

#endif /* COROUTINE_KANDELO_CONTEXT_H */
COROEOF

cat > "$KANDELO_COROUTINE_DIR/Context.c" <<'COROEOF'
#include "Context.h"

int ruby_kandelo_coroutine_backend;

void
coroutine_kandelo_entry(void *argument)
{
    struct coroutine_context *context = argument;
    context->start(context->from, context);
}
COROEOF

if ! grep -q 'kandelo_require_libraries_state' "$SRC_DIR/ruby.c"; then
    echo "==> Patching ruby.c: keeping command-line -r preload roots visible..."
    patch -d "$SRC_DIR" -p1 < "$SCRIPT_DIR/patches/kandelo-require-libraries-roots.patch"
fi

# WHY: CRuby already routes eligible unprivileged fork-then-exec operations
# through vfork when HAVE_WORKING_VFORK is true. Keep process.c on that upstream
# path; a stale #1166 work directory must fail rather than silently rebuilding
# the package-specific posix_spawn backend.
if grep -q 'kandelo_execarg_can_posix_spawn' "$SRC_DIR/process.c"; then
    echo "ERROR: Ruby process.c still contains the retired #1166 patch" >&2
    exit 1
fi
grep -F '#if defined(HAVE_WORKING_VFORK)' "$SRC_DIR/process.c" >/dev/null || {
    echo "ERROR: Ruby process.c is missing the upstream vfork selection guard" >&2
    exit 1
}
grep -F 'pid = vfork();' "$SRC_DIR/process.c" >/dev/null || {
    echo "ERROR: Ruby process.c is missing the upstream vfork call" >&2
    exit 1
}

reject_asyncify_coroutine() {
    if [ -f Makefile ] && grep -Eq '^(COROUTINE_TYPE = asyncify|COROUTINE_H = coroutine/asyncify/Context\.h)$|wasm/(setjmp|fiber|runtime|machine)|--asyncify|asyncify_' Makefile; then
        cat >&2 <<'EOF'
ERROR: Ruby selected upstream WASI Asyncify build inputs.
Kandelo packages must use Kandelo libc setjmp/SJLJ and wasm-fork-instrument,
not Ruby's legacy wasm/asyncify coroutine, setjmp, or POSTLINK path.
EOF
        exit 1
    fi
}

# ─── Phase 1: Build host-native Ruby ─────────────────────────────────
# The cross build runs the host miniruby as its BASERUBY. Ruby's installer
# (tool/rbinstall.rb) also loads RubyGems to install default and bundled gems
# and their executables, which needs a full Ruby with native extensions such as
# monitor, so the host build is completed and installed too.
HOST_RUBY="$HOST_BUILD_DIR/install/bin/ruby"
if [ ! -x "$HOST_RUBY" ]; then
    echo "==> Building host Ruby (native build)..."
    mkdir -p "$HOST_BUILD_DIR"
    cd "$HOST_BUILD_DIR"
    "$SRC_DIR/configure" \
        --prefix="$HOST_BUILD_DIR/install" \
        --disable-install-doc \
        --disable-install-rdoc \
        --disable-jit-support \
        --with-out-ext=openssl,fiddle,readline
    make -j"$(sysctl -n hw.ncpu 2>/dev/null || nproc)"
    make install
    cd "$REPO_ROOT"
fi

HOST_MINIRUBY="$HOST_BUILD_DIR/miniruby"
echo "==> Host miniruby: $HOST_MINIRUBY"
"$HOST_MINIRUBY" -e 'puts "Ruby #{RUBY_VERSION} miniruby OK"'
"$HOST_RUBY" -e 'require "monitor"; puts "Ruby #{RUBY_VERSION} host ruby OK"'

# ─── Phase 2: Cross-compile Ruby for wasm32-kandelo ────────────────────
echo "==> Cross-compiling Ruby for wasm32-kandelo..."
rm -rf "$CROSS_BUILD_DIR" "$INSTALL_DIR" "$BIN_DIR"
mkdir -p "$CROSS_BUILD_DIR"
cd "$CROSS_BUILD_DIR"
RUBY_TOOL_DIR="$CROSS_BUILD_DIR/kandelo-tools"
RUBY_CC_COMMAND="kandelo-ruby-cc"
BASERUBY_COMMAND="kandelo-baseruby"
mkdir -p "$RUBY_TOOL_DIR"
cat > "$RUBY_TOOL_DIR/$BASERUBY_COMMAND" <<EOF
#!/usr/bin/env bash
exec "$HOST_MINIRUBY" -I"$CROSS_BUILD_DIR" -I"$SRC_DIR/lib" --disable=gems "\$@"
EOF
cp "$SCRIPT_DIR/kandelo-ruby-cc" "$RUBY_TOOL_DIR/$RUBY_CC_COMMAND"
chmod +x \
    "$RUBY_TOOL_DIR/$BASERUBY_COMMAND" \
    "$RUBY_TOOL_DIR/$RUBY_CC_COMMAND"
export KANDELO_RUBY_WORK_DIR="$WORK_DIR"
export PATH="$RUBY_TOOL_DIR:$PATH"
cat > "$CROSS_BUILD_DIR/rbconfig.rb" <<'RBCONFIG_EOF'
module RbConfig
  CONFIG = {"EXECUTABLE_EXTS" => ""}
end
RBCONFIG_EOF

if [ ! -f Makefile ]; then
    # Configure as Kandelo's wasm32-kandelo host, not upstream WASI. Ruby's
    # wasi target wires in wasm/asyncify setjmp/fiber sources and a POSTLINK
    # asyncify transform; Kandelo uses libc's wasm SJLJ lowering, the
    # local-root-spill pass, and explicit wasm-fork-instrument below.
    # Prism remains available explicitly, but its Ruby 4 compiler path traps on
    # Kandelo wasm32-kandelo while compiling Psych::Visitors::ToRuby.
    # Ruby parser/compiler paths are stack-heavy, and local-root spilling
    # adds small linear-stack frames to preserve VALUE visibility for GC.
    #
    # GC compaction is compiled out. Its read barrier makes moved heap pages
    # PROT_NONE and relies on the fault to fix references; Kandelo has no page
    # protection, so a "protected" page would be read silently and compaction
    # would corrupt the heap. GC.compact raises NotImplementedError instead.
    #
    # Ruby's M:N thread scheduler is off (USE_MN_THREADS=0). thread_pthread.c
    # turns it on whenever <sys/epoll.h> exists, and it runs Ruby threads as
    # coroutines that move between native threads. Kandelo's coroutine backend
    # (coroutine/kandelo above) cannot switch stacks, so a Ractor's thread
    # trapped on a null function. Ruby disables M:N the same way for its
    # pthread coroutine backend.
    # This is also what keeps the declared mprotect fiction (package.toml) to
    # fiber stack guards: heap pages and guard pages are both 64 KiB, so the
    # fiction's length limit alone could not tell them apart.
    # Ruby's socket extension cannot run its fd-passing test while cross
    # compiling and asks for the answer. Kandelo matches Linux: Ruby's own
    # RECVMSG_WITH_MSG_PEEK_ALLOCATE_FD_TEST (ext/socket/extconf.rb) exits 0
    # inside Kandelo, so recvmsg() with MSG_PEEK allocates passed descriptors
    # (--enable-close-fds-by-recvmsg-with-peek).
    #
    # Configure answers come from sdk/config.site, as for every SDK build.
    # config.site-wasm32-kandelo layers Ruby's own run-test answers on top.
    KANDELO_SDK_CONFIG_SITE="$REPO_ROOT/sdk/config.site" \
    CONFIG_SITE="$SCRIPT_DIR/config.site-wasm32-kandelo" \
    CC="$RUBY_CC_COMMAND" \
    LD=wasm32-kandelo-cc \
    AR=wasm32-kandelo-ar \
    RANLIB=wasm32-kandelo-ranlib \
    NM=wasm32-kandelo-nm \
    STRIP=wasm32-kandelo-strip \
    PKG_CONFIG=wasm32-kandelo-pkg-config \
    PKG_CONFIG_PATH="$SYSROOT/lib/pkgconfig:$ZLIB_PREFIX/lib/pkgconfig:$OPENSSL_PREFIX/lib/pkgconfig" \
    BASERUBY="$BASERUBY_COMMAND" \
    KANDELO_CROSS_COMPILE=1 \
    CFLAGS="-O2" \
    CPPFLAGS="-DRUBY_KANDELO_POSIX=1 -DGC_CAN_COMPILE_COMPACTION=0 -DUSE_MN_THREADS=0 -I$ZLIB_PREFIX/include -I$OPENSSL_PREFIX/include -I$KANDELO_CONTINUATION_DIR/include" \
    LDFLAGS="-L$ZLIB_PREFIX/lib -L$OPENSSL_PREFIX/lib -L$KANDELO_CONTINUATION_DIR/lib" \
    LIBS="-lkandelo-continuation" \
    "$SRC_DIR/configure" \
        --host="$(wasm32-kandelo-configure --print-host)" \
        --build="$(uname -m)-apple-darwin" \
        --prefix="$GUEST_PREFIX" \
        --with-baseruby="$BASERUBY_COMMAND" \
        --with-thread=pthread \
        --with-coroutine=kandelo \
        --with-parser=parse.y \
        --disable-shared \
        --enable-static \
        --disable-install-doc \
        --disable-install-rdoc \
        --disable-jit-support \
        --disable-yjit \
        --disable-rjit \
        --without-gmp \
        --with-openssl-dir="$OPENSSL_PREFIX" \
        --without-fiddle \
        --without-readline \
        --with-static-linked-ext \
        --with-ext=stringio,zlib,monitor,psych,digest,digest/md5,digest/sha1,digest/sha2,json,json/parser,json/generator,strscan,date,etc,fcntl,io/console,io/nonblock,io/wait,openssl,pty,socket,continuation,ripper \
        --with-out-ext=fiddle,readline,syslog,nkf,bigdecimal \
        --enable-close-fds-by-recvmsg-with-peek \
        2>&1 | tail -50

    echo "==> Configure complete."

    reject_asyncify_coroutine

    if [ -f Makefile ]; then
        echo "==> Ensuring Ruby generated POSTLINK is disabled (root-spill/fork instrumentation run explicitly after make)..."
        perl -0pi -e 's/^POSTLINK\s*=.*$/POSTLINK = :/mg' Makefile
    fi

    RUBY_ARCH="$(sed -n 's/^arch = //p' Makefile)"
    : "${RUBY_ARCH:?Ruby configure did not select an architecture}"
    CONFIG_H=".ext/include/$RUBY_ARCH/ruby/config.h"
    [ -f "$CONFIG_H" ] || { echo "ERROR: Ruby configure did not write $CONFIG_H" >&2; exit 1; }
    grep -Eq '^#define HAVE_VFORK 1$' "$CONFIG_H" || {
        echo "ERROR: Ruby configure did not retain HAVE_VFORK" >&2
        exit 1
    }
    grep -Eq '^#define HAVE_WORKING_VFORK 1$' "$CONFIG_H" || {
        echo "ERROR: Ruby configure did not select working vfork" >&2
        exit 1
    }
fi

reject_asyncify_coroutine

if [ -f Makefile ]; then
    grep -Eq '^CPPFLAGS = .*-DGC_CAN_COMPILE_COMPACTION=0' Makefile || {
        echo "ERROR: Ruby's Makefile lost -DGC_CAN_COMPILE_COMPACTION=0; GC compaction" >&2
        echo "       needs page protection Kandelo does not have (see package.toml)" >&2
        exit 1
    }
    grep -Eq '^CPPFLAGS = .*-DUSE_MN_THREADS=0' Makefile || {
        echo "ERROR: Ruby's Makefile lost -DUSE_MN_THREADS=0; M:N threads need" >&2
        echo "       coroutine stack switching Kandelo's backend does not have" >&2
        exit 1
    }
    perl -0pi -e 's/^(CPPFLAGS = )(?!.*RUBY_KANDELO_POSIX)/$1-DRUBY_KANDELO_POSIX=1 /m' Makefile
fi

# Pre-create .revision.time and revision.h to skip VCS revision detection
# BASERUBY (host miniruby) needs -I for stdlib to run file2lastrev.rb,
# so we pass it through BASERUBY to make.
if [ ! -f .revision.time ]; then
    touch .revision.time
fi
if [ ! -f revision.h ]; then
    cat > revision.h << 'REVEOF'
#define RUBY_REVISION "wasm32-kandelo"
#define RUBY_FULL_REVISION "wasm32-kandelo"
REVEOF
fi

# execinfo.h (backtrace) not available — create header with declarations only
if [ ! -f "$SYSROOT/include/execinfo.h" ]; then
    echo "==> Creating stub execinfo.h..."
    cat > "$SYSROOT/include/execinfo.h" << 'EXECEOF'
/* Stub execinfo.h for wasm32-kandelo — no backtrace support */
#ifndef _EXECINFO_H
#define _EXECINFO_H
int backtrace(void **buffer, int size);
char **backtrace_symbols(void *const *buffer, int size);
void backtrace_symbols_fd(void *const *buffer, int size, int fd);
#endif
EXECEOF
fi

echo "==> Building Ruby (wasm32)..."
export KANDELO_CROSS_COMPILE=1
RUBY_MAKE_ARGS=(
    -j"$(sysctl -n hw.ncpu 2>/dev/null || nproc)"
)

# ---------------------------------------------------------------------------
# Builtin binary: precompiled instruction sequences for Ruby's builtin
# features (kernel.rb, array.rb, ..., and gem_prelude.rb).
#
# A native build has its miniruby compile them into builtin_binary.rbbin,
# which builtin.c embeds. configure turns this off when cross compiling
# ("miniruby cannot run if cross compiling"), so ruby compiled them from
# source at every startup and never ran gem_prelude: RubyGems did not load
# unless a script asked for it (-rrubygems).
#
# Here miniruby can run: build the wasm32 miniruby and run the same
# generator, with upstream's MINIRUBY flags, inside a Kandelo computer, so the
# instruction sequences are the target's own. builtin_binary.rbbin's own make
# rule (BUILTIN_BINARY=no) has no prerequisites, so make keeps this file, and
# builtin.o, which depends on it, is compiled with it.
# ---------------------------------------------------------------------------
echo "==> Building wasm32 miniruby for the builtin binary..."
make "${RUBY_MAKE_ARGS[@]}" miniruby
# Ruby's conservative GC finds VALUEs only in linear memory; miniruby
# allocates enough while compiling to collect, so spill its locals as ruby.wasm's are.
# The kernel runs only fork-instrumented programs, so instrument it as well.
"$REPO_ROOT/scripts/run-wasm-local-root-spill.sh" --profile ruby miniruby -o miniruby.roots
"$REPO_ROOT/scripts/run-wasm-fork-instrument.sh" miniruby.roots -o miniruby.instr

BUILTIN_WS="$WORK_DIR/ruby-builtin-binary"
rm -rf "$BUILTIN_WS"
mkdir -p "$BUILTIN_WS"
# The instrumenters write their output without the execute bit.
install -m 0755 miniruby.instr "$BUILTIN_WS/miniruby"
rm -f miniruby.roots miniruby.instr
source "$REPO_ROOT/scripts/guest-build.sh"
echo "==> Generating builtin_binary.rbbin with miniruby inside Kandelo..."
kandelo_guest_build --workspace "$BUILTIN_WS" \
    --input "/src=$SRC_DIR" \
    -- /build/miniruby -I/src/lib -I/build \
        /src/tool/generic_erb.rb -o /build/builtin_binary.rbbin \
        /src/template/builtin_binary.rbbin.tmpl
grep -q '^#define BUILTIN_BINARY_SIZE [1-9]' "$BUILTIN_WS/builtin_binary.rbbin" || {
    echo "ERROR: miniruby did not generate the builtin binary" >&2
    exit 1
}
cp "$BUILTIN_WS/builtin_binary.rbbin" builtin_binary.rbbin

make "${RUBY_MAKE_ARGS[@]}" 2>&1 || {
    echo "ERROR: full Ruby build failed; refusing to publish miniruby as ruby.wasm." >&2
    exit 1
}

if [ ! -f exts.mk ]; then
    echo "ERROR: Ruby extension makefile was not generated" >&2
    exit 1
fi

# ---------------------------------------------------------------------------
# sqlite3 gem as a built-in static extension — the first native gem on Kandelo.
#
# SQLite remains available before any runtime gem installation. We compile the SQLite
# amalgamation (same distribution the `sqlite` package uses) together with the
# sqlite3 gem's C extension into one static archive and add it to the static-ext
# link, so guest code can `require "sqlite3"`. No gem source patches are needed
# on Ruby 4.0: the gem already uses the public rb_integer_pack path.
#
# The extinit generator maps a feature name to Init_<name with '/'→'_'>, so the
# feature "sqlite3/sqlite3_native" wants Init_sqlite3_sqlite3_native, while the
# gem defines Init_sqlite3_native — a tiny alias shim bridges the two.
# ---------------------------------------------------------------------------
SQLITE_WORK="$WORK_DIR/sqlite3-ext-src"
SQLITE_EXT_DIR="$CROSS_BUILD_DIR/ext/sqlite3"
mkdir -p "$SQLITE_WORK" "$SQLITE_EXT_DIR"
kandelo_package_stage_source_dependency sqlite-amalgamation-source "$SQLITE_WORK/amalg" "$WORK_DIR"
kandelo_package_stage_source_dependency sqlite3-ruby-source "$SQLITE_WORK/gem" "$WORK_DIR"
mkdir -p "$SQLITE_WORK/gem/data"
tar -xzf "$SQLITE_WORK/gem/data.tar.gz" -C "$SQLITE_WORK/gem/data"
cp -R "$SQLITE_WORK/gem/data/ext" "$SQLITE_WORK/gem/ext"
cp -R "$SQLITE_WORK/gem/data/lib" "$SQLITE_WORK/gem/lib"

echo "==> Compiling built-in sqlite3 extension..."
SQLITE_GEMEXT="$SQLITE_WORK/gem/ext/sqlite3"
cp "$SQLITE_WORK/amalg/sqlite3.h" "$SQLITE_GEMEXT/sqlite3.h"
# SQLITE_ENABLE_COLUMN_METADATA makes HAVE_SQLITE3_COLUMN_DATABASE_NAME below
# true (the sqlite package builds the same way). Without it the gem referenced
# sqlite3_column_database_name that nothing defined: the link used to succeed
# and Statement#database_name trapped; with honest links it fails to link.
SQLITE_CFG="-DSQLITE_THREADSAFE=0 -DSQLITE_OMIT_LOAD_EXTENSION -DSQLITE_DEFAULT_MEMSTATUS=0 \
-DSQLITE_ENABLE_COLUMN_METADATA"
SQLITE_GEM_DEFS="-DHAVE_SQLITE3_H -DHAVE_RB_INTEGER_PACK -DHAVE_RB_PROC_ARITY \
-DHAVE_RB_ENC_INTERNED_STR_CSTR -DHAVE_SQLITE3_INITIALIZE -DHAVE_SQLITE3_BACKUP_INIT \
-DHAVE_SQLITE3_COLUMN_DATABASE_NAME -DHAVE_SQLITE3_OPEN_V2 -DHAVE_SQLITE3_PREPARE_V2"
SQLITE_RUBY_INCS="-I$SRC_DIR/include -I.ext/include/$RUBY_ARCH -I$SQLITE_GEMEXT"
wasm32-kandelo-cc -O2 $SQLITE_CFG -I"$SQLITE_WORK/amalg" \
    -c "$SQLITE_WORK/amalg/sqlite3.c" -o "$SQLITE_EXT_DIR/sqlite3_amalg.o"
for c in aggregator backup database exception sqlite3 statement; do
    wasm32-kandelo-cc -O2 $SQLITE_RUBY_INCS $SQLITE_GEM_DEFS \
        -c "$SQLITE_GEMEXT/$c.c" -o "$SQLITE_EXT_DIR/gem_$c.o"
done
cat > "$SQLITE_EXT_DIR/shim.c" <<'SQLITE_SHIM'
/* extinit calls Init_sqlite3_sqlite3_native for feature "sqlite3/sqlite3_native";
 * the gem defines Init_sqlite3_native. Bridge the two. */
void Init_sqlite3_native(void);
void Init_sqlite3_sqlite3_native(void) { Init_sqlite3_native(); }
SQLITE_SHIM
wasm32-kandelo-cc -O2 -c "$SQLITE_EXT_DIR/shim.c" -o "$SQLITE_EXT_DIR/shim.o"
rm -f "$SQLITE_EXT_DIR/sqlite3.a"
wasm32-kandelo-ar rcs "$SQLITE_EXT_DIR/sqlite3.a" \
    "$SQLITE_EXT_DIR/sqlite3_amalg.o" \
    "$SQLITE_EXT_DIR/gem_aggregator.o" "$SQLITE_EXT_DIR/gem_backup.o" \
    "$SQLITE_EXT_DIR/gem_database.o" "$SQLITE_EXT_DIR/gem_exception.o" \
    "$SQLITE_EXT_DIR/gem_sqlite3.o" "$SQLITE_EXT_DIR/gem_statement.o" \
    "$SQLITE_EXT_DIR/shim.o"
wasm32-kandelo-ranlib "$SQLITE_EXT_DIR/sqlite3.a"
echo "==> sqlite3 ext archive ready"

# ---------------------------------------------------------------------------
# bootsnap and msgpack gems as built-in static extensions, as Homebrew's
# Portable Ruby ships them (homebrew-core's portable-ruby formula: its
# bootsnap and msgpack resources, built with --with-static-linked-ext).
#
# Homebrew loads bootsnap at startup when HOMEBREW_BOOTSNAP_GEM_PATH names it.
# bootsnap caches each Ruby file's compiled instruction sequence and the load
# path's directory listings, so a brew command neither recompiles Homebrew's
# Ruby nor searches the load path file by file; a Kandelo guest pays dearly
# for both. bootsnap's compile cache stores its keys with msgpack.
#
# Homebrew runs a system Ruby with --disable=gems, so the gems' Ruby libraries
# go into the standard library directory below, where `require "msgpack"`
# finds them without RubyGems. The versions are the portable-ruby formula's.
#
# The extinit names follow the feature names, as for sqlite3 above:
# "msgpack/msgpack" and "bootsnap/bootsnap" want Init_msgpack_msgpack and
# Init_bootsnap_bootsnap, while the gems define Init_msgpack and Init_bootsnap.
# The defines are what each gem's extconf.rb finds for CRuby 4.0 on Kandelo.
# ---------------------------------------------------------------------------
stage_static_gem() {
    local package="$1" dir="$2"
    rm -rf "$dir"
    mkdir -p "$dir"
    kandelo_package_stage_source_dependency "$package" "$dir/gem" "$WORK_DIR"
    mkdir -p "$dir/data"
    tar -xzf "$dir/gem/data.tar.gz" -C "$dir/data"
}

MSGPACK_WORK="$WORK_DIR/msgpack-ext-src"
MSGPACK_EXT_DIR="$CROSS_BUILD_DIR/ext/msgpack"
stage_static_gem msgpack-ruby-source "$MSGPACK_WORK"
mkdir -p "$MSGPACK_EXT_DIR"
echo "==> Compiling built-in msgpack extension..."
MSGPACK_GEMEXT="$MSGPACK_WORK/data/ext/msgpack"
MSGPACK_DEFS="-DHAVE_RB_ENC_INTERNED_STR -DHAVE_RB_HASH_NEW_CAPA \
-DHAVE_RB_PROC_CALL_WITH_BLOCK -DHAVE_RB_GC_MARK_LOCATIONS \
-DHASH_ASET_DEDUPE=1 -DSTR_UMINUS_DEDUPE_FROZEN=1"
MSGPACK_OBJS=""
for src in "$MSGPACK_GEMEXT"/*.c; do
    obj="$MSGPACK_EXT_DIR/$(basename "$src" .c).o"
    wasm32-kandelo-cc -O2 -std=gnu99 -fvisibility=hidden \
        -I"$SRC_DIR/include" -I".ext/include/$RUBY_ARCH" -I"$MSGPACK_GEMEXT" \
        $MSGPACK_DEFS -c "$src" -o "$obj"
    MSGPACK_OBJS="$MSGPACK_OBJS $obj"
done
cat > "$MSGPACK_EXT_DIR/shim.c" <<'MSGPACK_SHIM'
/* extinit calls Init_msgpack_msgpack for feature "msgpack/msgpack";
 * the gem defines Init_msgpack. Bridge the two. */
void Init_msgpack(void);
void Init_msgpack_msgpack(void) { Init_msgpack(); }
MSGPACK_SHIM
wasm32-kandelo-cc -O2 -c "$MSGPACK_EXT_DIR/shim.c" -o "$MSGPACK_EXT_DIR/shim.o"
rm -f "$MSGPACK_EXT_DIR/msgpack.a"
# shellcheck disable=SC2086 # MSGPACK_OBJS is a list of paths without spaces.
wasm32-kandelo-ar rcs "$MSGPACK_EXT_DIR/msgpack.a" $MSGPACK_OBJS "$MSGPACK_EXT_DIR/shim.o"
wasm32-kandelo-ranlib "$MSGPACK_EXT_DIR/msgpack.a"

BOOTSNAP_WORK="$WORK_DIR/bootsnap-ext-src"
BOOTSNAP_EXT_DIR="$CROSS_BUILD_DIR/ext/bootsnap"
stage_static_gem bootsnap-ruby-source "$BOOTSNAP_WORK"
echo "==> Patching bootsnap: enabling its caches on Kandelo..."
patch -d "$BOOTSNAP_WORK/data" -p1 < "$SCRIPT_DIR/patches/bootsnap-kandelo-platform.patch"
mkdir -p "$BOOTSNAP_EXT_DIR"
echo "==> Compiling built-in bootsnap extension..."
wasm32-kandelo-cc -O3 -std=c99 -D_GNU_SOURCE \
    -DHAVE_FDATASYNC -DHAVE_FSTATAT -DHAVE_STRUCT_DIRENT_D_TYPE \
    -I"$SRC_DIR/include" -I".ext/include/$RUBY_ARCH" \
    -c "$BOOTSNAP_WORK/data/ext/bootsnap/bootsnap.c" -o "$BOOTSNAP_EXT_DIR/bootsnap.o"
cat > "$BOOTSNAP_EXT_DIR/shim.c" <<'BOOTSNAP_SHIM'
/* extinit calls Init_bootsnap_bootsnap for feature "bootsnap/bootsnap";
 * the gem defines Init_bootsnap. Bridge the two. */
void Init_bootsnap(void);
void Init_bootsnap_bootsnap(void) { Init_bootsnap(); }
BOOTSNAP_SHIM
wasm32-kandelo-cc -O2 -c "$BOOTSNAP_EXT_DIR/shim.c" -o "$BOOTSNAP_EXT_DIR/shim.o"
rm -f "$BOOTSNAP_EXT_DIR/bootsnap.a"
wasm32-kandelo-ar rcs "$BOOTSNAP_EXT_DIR/bootsnap.a" \
    "$BOOTSNAP_EXT_DIR/bootsnap.o" "$BOOTSNAP_EXT_DIR/shim.o"
wasm32-kandelo-ranlib "$BOOTSNAP_EXT_DIR/bootsnap.a"
echo "==> msgpack and bootsnap ext archives ready"

# openssl/ssl.rb requires the native io/nonblock extension at load time.
STATIC_EXTINITS="continuation date_core digest digest/md5 digest/sha1 digest/sha2 etc fcntl io/console io/nonblock io/wait json/ext/generator json/ext/parser monitor openssl psych pty ripper socket stringio strscan zlib sqlite3/sqlite3_native msgpack/msgpack bootsnap/bootsnap"
STATIC_EXTOBJS="ext/extinit.o ext/continuation/continuation.a ext/date/date_core.a ext/digest/digest.a ext/digest/md5/md5.a ext/digest/sha1/sha1.a ext/digest/sha2/sha2.a ext/etc/etc.a ext/fcntl/fcntl.a ext/io/console/console.a ext/io/nonblock/nonblock.a ext/io/wait/wait.a ext/json/generator/generator.a ext/json/parser/parser.a ext/monitor/monitor.a ext/openssl/openssl.a ext/psych/psych.a ext/pty/pty.a ext/ripper/ripper.a ext/socket/socket.a ext/stringio/stringio.a ext/strscan/strscan.a ext/zlib/zlib.a ext/sqlite3/sqlite3.a ext/msgpack/msgpack.a ext/bootsnap/bootsnap.a"
STATIC_ENCOBJS="enc/encinit.o enc/libenc.a enc/libtrans.a"
STATIC_EXTLIBS="-lyaml -lz -lssl -lcrypto"
STATIC_LINK_PATHS="-L. -L$SYSROOT/lib -L$ZLIB_PREFIX/lib -L$OPENSSL_PREFIX/lib -L$KANDELO_CONTINUATION_DIR/lib"
# WHY: CRuby's POSIX loader binds extension imports to this executable's
# Ruby API. The existing archive and builtins remain statically linked.
# A side module's libc imports resolve against this executable's exports, so
# keep the libc functions gem extensions call available even when Ruby's own
# calls to them are inlined and the final link would omit them from the
# static libc archive: memcmp, and strlen and isxdigit, which Homebrew's gems
# (bigdecimal, prism, rbs) import.
RUBY_EXTENSION_LIBC="memcmp strlen isxdigit"
RUBY_EXTENSION_LIBC_LDFLAGS=""
for symbol in $RUBY_EXTENSION_LIBC; do
    RUBY_EXTENSION_LIBC_LDFLAGS="$RUBY_EXTENSION_LIBC_LDFLAGS -Wl,-u,$symbol,--export=$symbol"
done
FINAL_RUBY_LDFLAGS="$STATIC_LINK_PATHS -rdynamic -ldl$RUBY_EXTENSION_LIBC_LDFLAGS"

echo "==> Relinking Ruby with static extensions and encodings..."
make -f exts.mk \
    libdir="$GUEST_PREFIX/lib" \
    LIBRUBY_EXTS=./.libruby-with-ext.time \
    "EXTENCS=$STATIC_ENCOBJS" \
    "BASERUBY=$BASERUBY_COMMAND" \
    "MINIRUBY=$BASERUBY_COMMAND -I. -r$RUBY_ARCH-fake" \
    static

# Regenerate extinit.c from the augmented EXTINITS so the built-in sqlite3 ext
# is registered. The exts.mk static step above regenerates it from the
# configured ext list (without sqlite3); removing it forces the final `make
# ruby` to rebuild it from the EXTINITS passed below.
rm -f ext/extinit.c ext/extinit.o

# Ruby's generated LDFLAGS include CFLAGS. Passing those compile flags through
# the final wasm32 link produces a smaller executable shape that loses the
# validated Ruby GC/root behavior. Keep the final link to linker paths plus the
# explicit 1 MiB stack, matching the known-good fullmake package artifact.
make \
    "LDFLAGS=$FINAL_RUBY_LDFLAGS" \
    "EXTOBJS=$STATIC_EXTOBJS $STATIC_ENCOBJS" \
    "EXTLIBS=$STATIC_EXTLIBS" \
    "EXTLDFLAGS=$STATIC_LINK_PATHS" \
    "EXTINITS=$STATIC_EXTINITS" \
    SHOWFLAGS= \
    ruby

# Collect binary
mkdir -p "$BIN_DIR"
if [ -f ruby ]; then
    cp ruby "$BIN_DIR/ruby.wasm"
else
    echo "ERROR: full Ruby binary not found after build" >&2
    exit 1
fi

ROOT_SPILL="$REPO_ROOT/scripts/run-wasm-local-root-spill.sh"
FORK_INSTRUMENT="$REPO_ROOT/scripts/run-wasm-fork-instrument.sh"
echo "==> Applying wasm-local-root-spill to ruby.wasm..."
"$ROOT_SPILL" --profile ruby "$BIN_DIR/ruby.wasm" -o "$BIN_DIR/ruby.wasm.roots"
mv "$BIN_DIR/ruby.wasm.roots" "$BIN_DIR/ruby.wasm"
echo "==> Applying wasm-fork-instrument to ruby.wasm..."
"$FORK_INSTRUMENT" --side-modules=assume-all-entries-fork-returning "$BIN_DIR/ruby.wasm" -o "$BIN_DIR/ruby.wasm.instr"
mv "$BIN_DIR/ruby.wasm.instr" "$BIN_DIR/ruby.wasm"

# Install stdlib and default RubyGems/Bundler files under the selected guest
# prefix. Direct package builds retain /usr; packaged guest builds select their
# stable guest opt prefix so Ruby's built-in load path works after pouring.
echo "==> Installing Ruby runtime..."
mkdir -p "$INSTALL_DIR"
RUBY_INSTALL_ROOT="$INSTALL_DIR$GUEST_PREFIX"
RUBY_LIB_DIR="$RUBY_INSTALL_ROOT/lib/ruby/${RUBY_MAJOR_MINOR}.0"
# Ruby's own installer places the stdlib, the default gems and their
# specifications, the bundled gems, and RubyGems-generated executables (gem,
# bundle, irb, ...), as it does natively. It runs the host Ruby: BASERUBY for
# RubyGems, and MINIRUBY with the target's fake rbconfig so the installed
# paths and executables are the wasm32 target's. `-o main` keeps make from
# relinking ruby without the static extension and encoding objects linked
# above. Bundled gems with C extensions are skipped, as their extensions are
# not cross-built.
make install -o main \
    DESTDIR="$INSTALL_DIR" \
    "BASERUBY=$HOST_RUBY" \
    "MINIRUBY=$HOST_RUBY -I. -r$RUBY_ARCH-fake"
# The installed interpreter is the unprocessed link output; the package ships
# the root-spilled, fork-instrumented ruby.wasm instead.
rm -f "$RUBY_INSTALL_ROOT/bin/ruby"
# Install the sqlite3 gem's Ruby-side library (the C ext is linked in above).
if [ -d "$SQLITE_WORK/gem/lib" ]; then
    echo "==> Installing sqlite3 gem Ruby library..."
    cp "$SQLITE_WORK/gem/lib/sqlite3.rb" "$RUBY_LIB_DIR/"
    cp -R "$SQLITE_WORK/gem/lib/sqlite3" "$RUBY_LIB_DIR/"
fi
# Install the msgpack and bootsnap gems' Ruby libraries (their C extensions
# are linked in above).
echo "==> Installing msgpack and bootsnap Ruby libraries..."
cp -R "$MSGPACK_WORK/data/lib/." "$RUBY_LIB_DIR/"
cp -R "$BOOTSNAP_WORK/data/lib/." "$RUBY_LIB_DIR/"
# Reproducibility: rbconfig.rb records the exact configure flags, which embed
# absolute build-scratch dependency paths — e.g. `-L<cache-root>/source-only-v1/
# compiled/libs/zlib-<key>/lib` in configure_args/CPPFLAGS/LDFLAGS/DLDFLAGS.
# The <dep>-<key> tail is deterministic; only the build-scratch roots vary with
# the build location, so canonicalize them to the same stable prefixes the SDK
# cc wrapper uses for -ffile-prefix-map, keeping the generated config identical
# across build locations. Rewrite the more-specific work dir first so its
# occurrences are not partially rewritten by the broader cache-root rule.
canonicalize_rbconfig_paths() {
    local f="$1"
    [ -f "$f" ] || return 0
    perl -pi -e "s{\Q$WORK_DIR\E}{/usr/src/kandelo-build/ruby}g" "$f"
    if [ -n "${KANDELO_SOURCE_ONLY_CACHE_ROOT:-}" ]; then
        perl -pi -e "s{\Q$KANDELO_SOURCE_ONLY_CACHE_ROOT\E}{/usr/src/kandelo-build-deps}g" "$f"
    fi
}
RUBY_ARCH_DIR="$RUBY_LIB_DIR/$RUBY_ARCH"
canonicalize_rbconfig_paths "$RUBY_ARCH_DIR/rbconfig.rb"
"$HOST_RUBY" "$SCRIPT_DIR/install-rbconfig.rb" "$RUBY_ARCH_DIR/rbconfig.rb"

grep -q '^#define HAVE_DLOPEN 1$' ".ext/include/$RUBY_ARCH/ruby/config.h"
test -n "$(find "$RUBY_INSTALL_ROOT/include" -name ruby.h -print -quit)"
test -n "$(find "$RUBY_INSTALL_ROOT/include" -path '*/ruby/config.h' -print -quit)"

for installed in "$RUBY_ARCH_DIR/rbconfig.rb" "$RUBY_LIB_DIR/rubygems.rb" \
    "$RUBY_INSTALL_ROOT/bin/gem" "$RUBY_INSTALL_ROOT/bin/bundle" "$RUBY_INSTALL_ROOT/bin/irb"; do
    if [ ! -f "$installed" ]; then
        echo "ERROR: Ruby's make install did not install $installed" >&2
        exit 1
    fi
done

rm -f "$RUNTIME_ZIP"
RUNTIME_STAGE="$(mktemp -d)"
trap 'rm -rf "$RUNTIME_STAGE"' EXIT
mkdir -p "$RUNTIME_STAGE/usr/lib"
# Keep the archive's existing /usr payload layout. The direct package VFS
# overlays it at /, while the Formula treats it as a portable staging tree and
# installs the contents into its keg. The generated rbconfig and executable
# still retain the selected guest prefix.
cp -R "$RUBY_INSTALL_ROOT/lib/ruby" "$RUNTIME_STAGE/usr/lib/ruby"
cp -R "$RUBY_INSTALL_ROOT/bin" "$RUNTIME_STAGE/usr/bin"
cp -R "$RUBY_INSTALL_ROOT/include" "$RUNTIME_STAGE/usr/include"
# Produce a byte-reproducible archive: plain `zip -r` embeds each member's
# wall-clock mtime, so two builds minutes apart differ even with identical
# contents. The shared helper normalizes mtimes, entry order, and modes.
bash "$REPO_ROOT/images/vfs/scripts/create-deterministic-zip.sh" \
    "$RUNTIME_STAGE" "$RUNTIME_ZIP"
echo "==> Ruby runtime archive: $RUNTIME_ZIP"

echo ""
echo "==> Ruby built successfully!"
ls -lh "$BIN_DIR/ruby.wasm"
ls -lh "$RUNTIME_ZIP"

# Apply the normal artifact guards, then install into local-binaries for a
# direct build or only into the caller-owned output directory for a sealed
# resolver/Formula build.
source "$REPO_ROOT/scripts/install-local-binary.sh"
install_local_binary "$PACKAGE_NAME" "$BIN_DIR/ruby.wasm"
install_local_binary "$PACKAGE_NAME" "$RUNTIME_ZIP"
