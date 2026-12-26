#!/usr/bin/env bash
set -euo pipefail

# Build bash 5.2 for wasm32-posix-kernel.
#
# Uses the SDK's wasm32posix-configure wrapper for cross-compilation.
# Applies fork instrumentation so fork works (pipes, $(cmd), subshells).
#
# Output: packages/registry/bash/bin/bash.wasm for a direct build, or the
# resolver-owned WASM_POSIX_DEP_OUT_DIR.

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
source "$REPO_ROOT/scripts/package-build-roots.sh"
kandelo_package_load_source_metadata "$SCRIPT_DIR"
# shellcheck source=/dev/null
kandelo_package_prepare_build_roots "$SCRIPT_DIR" wasm32
WORK_DIR="$KANDELO_PACKAGE_WORK_DIR"
SRC_DIR="$WORK_DIR/bash-src"
BIN_DIR="$WORK_DIR/bin"
SYSROOT="$REPO_ROOT/sysroot"
BASH_VERSION_PKG="$WASM_POSIX_DEP_VERSION"
SOURCE_URL="$WASM_POSIX_DEP_SOURCE_URL"
SOURCE_SHA256="$WASM_POSIX_DEP_SOURCE_SHA256"
VERIFIED_SOURCE_DIR="${WASM_POSIX_DEP_SOURCE_DIR:-}"
SOURCE_MARKER="$SRC_DIR/.kandelo-bash-source"

if [ -n "${WASM_POSIX_DEP_WORK_DIR:-}" ] && [ -n "${WASM_POSIX_DEP_OUT_DIR:-}" ]; then
    export WASM_POSIX_INSTALL_LOCAL_MIRROR=0
    export WASM_POSIX_INSTALL_FORK_INSTRUMENTATION=auto
fi

# --- Prerequisites ---
if ! command -v wasm32posix-cc &>/dev/null; then
    echo "ERROR: wasm32posix-cc not found. Run 'npm link' in sdk/ first." >&2
    exit 1
fi

if [ ! -f "$SYSROOT/lib/libc.a" ]; then
    echo "ERROR: sysroot not found. Run: bash build.sh && bash scripts/build-musl.sh" >&2
    exit 1
fi

export WASM_POSIX_SYSROOT="$SYSROOT"
export WASM_POSIX_GLUE_DIR="$REPO_ROOT/libc/glue"

# --- Resolve ncurses via the dep cache (provides libtinfo for bash readline) ---
NCURSES_PREFIX="${WASM_POSIX_DEP_NCURSES_DIR:-}"
if [ -z "$NCURSES_PREFIX" ]; then
    echo "==> Resolving ncurses via cargo xtask build-deps..."
    HOST_TARGET="$(rustc -vV | awk '/^host/ {print $2}')"
    NCURSES_PREFIX="$(cd "$REPO_ROOT" && cargo run -p xtask --target "$HOST_TARGET" --quiet -- build-deps resolve ncurses)"
fi
if [ ! -f "$NCURSES_PREFIX/lib/libtinfo.a" ] || [ ! -f "$NCURSES_PREFIX/include/termcap.h" ]; then
    echo "ERROR: $WASM_POSIX_DEP_NCURSES_DIR at '$NCURSES_PREFIX' must provide libtinfo.a and termcap.h" >&2
    exit 1
fi
echo "==> ncurses at $NCURSES_PREFIX"
export CPPFLAGS="-I$NCURSES_PREFIX/include"
export LDFLAGS_NCURSES="-L$NCURSES_PREFIX/lib"

# --- Stage verified bash source ---
expected_source_marker="$(printf '%s\n%s\n%s\n%s\n%s' \
    "$BASH_VERSION_PKG" "$SOURCE_URL" "$SOURCE_SHA256" "$(shasum -a 256 < "$REPO_ROOT/sdk/src/refresh-gnu-config.py")" \
    "$(cat "$SCRIPT_DIR"/patches/*.patch | shasum -a 256)")"
if [ -d "$SRC_DIR" ] && \
   [ "$(cat "$SOURCE_MARKER" 2>/dev/null || true)" != "$expected_source_marker" ]; then
    rm -rf "$SRC_DIR" "$BIN_DIR"
fi
if [ ! -d "$SRC_DIR" ]; then
    echo "==> Staging verified bash $BASH_VERSION_PKG source..."
    kandelo_package_stage_verified_source bash "$SRC_DIR" \
        "$VERIFIED_SOURCE_DIR" "$SOURCE_URL" "$SOURCE_SHA256" "$WORK_DIR"
    # Kandelo patches (packages/registry/bash/patches): see each file's
    # comment for why.
    for patch in "$SCRIPT_DIR"/patches/*.patch; do
        kandelo_package_git_apply_patch "$SRC_DIR" "$patch"
    done
    printf '%s\n' "$expected_source_marker" >"$SOURCE_MARKER"
fi

cd "$SRC_DIR"

# --- Configure ---
if [ ! -f Makefile ]; then
    echo "==> Configuring bash for wasm32..."

    # Most cache variables come from sdk/config.site via wasm32posix-configure.
    # Only override bash-specific cache here.

    # Bash-specific cache — configure probes these with runtime tests we can't execute
    export bash_cv_mail_dir=/var/mail
    export bash_cv_job_control_missing=present
    export bash_cv_type_rlimit=quad_t
    export bash_cv_fpurge_missing=yes
    export bash_cv_sys_errlist=yes
    export bash_cv_func_strcasestr=yes
    export bash_cv_mkfifo_supported=yes
    export bash_cv_termcap_lib=libtinfo
    # The bare SDK sysroot has no termcap.h. This recipe supplies ncurses,
    # whose header declares PC, BC and UP owned by libtinfo.
    export ac_cv_header_termcap_h=yes
    export bash_cv_struct_timespec_in_time_h=yes
    export bash_cv_struct_stat_st_atim_tv_nsec=yes
    export bash_cv_dev_fd=absent
    export bash_cv_dev_stdin=absent

    # No loadable builtins. dlopen works on Kandelo, and configure would
    # find it in libc, but `enable -f` is rarely used and Kandelo ships no
    # loadable builtins. With them, bash links the dynamic loader, its fork
    # instrumentation takes the dynamic-linking role, and it links with
    # -rdynamic (see LOCAL_LDFLAGS below), which pushed bash past the
    # shell's eager boot budget. Without HAVE_DLOPEN/HAVE_DLSYM, `enable -f`
    # reports "dynamic loading not available".
    export ac_cv_lib_dl_dlopen=no
    export ac_cv_func_dlopen=no
    export ac_cv_func_dlclose=no
    export ac_cv_func_dlsym=no

    # Functions bash probes for that musl provides but the SDK config.site doesn't cover
    export ac_cv_func_getwd=no
    export ac_cv_func_sigrelse=no
    export ac_cv_func_ulimit=no
    export ac_cv_func_fpurge=no
    export ac_cv_func___fpurge=yes

    # glibc extensions not in musl — bash's configure wrongly detects them as
    # present when cross-compiling without link tests. Force bash to use its
    # own fallback implementations (shipped in lib/sh/).
    export ac_cv_func_mbschr=no
    export ac_cv_func_mbsnrtowcs=no
    export ac_cv_func_wcsnrtombs=no
    export ac_cv_func_fgets_unlocked=no
    export ac_cv_func_fputs_unlocked=no
    export ac_cv_func_getc_unlocked=no
    export ac_cv_func_getchar_unlocked=no
    export ac_cv_func_putc_unlocked=no
    export ac_cv_func_putchar_unlocked=no

    # -gline-tables-only keeps DWARF line tables for symbolication and
    # debug stack traces; the flag is kept for general debuggability.
    export CFLAGS="-O2 -gline-tables-only -Wno-implicit-function-declaration -Wno-int-conversion -Wno-incompatible-pointer-types"
    export LDFLAGS="${LDFLAGS_NCURSES:-}"

    # Stock shell startup uses compgen while resetting Bash's builtin command set
    # during every invocation. Keep programmable completion enabled even when
    # the image does not install interactive completion scripts.
    wasm32posix-configure \
        --prefix=/usr \
        --without-bash-malloc \
        --enable-readline \
        --enable-history \
        --enable-bang-history \
        --with-curses \
        --disable-nls \
        --disable-mem-scramble \
        --disable-net-redirections \
        --enable-progcomp \
        2>&1 | tail -30

    echo "==> Configure complete."
fi

# --- Patch host-generated files ---
# signames.c is generated by mksignames (host binary) using the build host's
# signal numbers. On macOS, SIGUSR1=30, but on Linux/wasm32 SIGUSR1=10.
# Regenerating after build is too late — signames.c is compiled in.
if [ -f support/signames.c ] || [ -f signames.c ]; then
    echo "==> Patching signal names for Linux/wasm32..."
    # Will be regenerated during make; we patch post-gen below
fi

# --- Patch readline Makefile: exclude duplicates of bash's own sources ---
# bash's bundled lib/readline/Makefile bundles shell.o, xmalloc.o, and xfree.o
# into libreadline.a and libhistory.a (they're included for standalone readline
# builds). When linked into bash, these collide with general.o/variables.o/
# xmalloc.o at the top level. Strip them from the archive object lists.
if [ -f lib/readline/Makefile ] && ! grep -q "wasm32 skip shell" lib/readline/Makefile; then
    echo "==> Patching lib/readline/Makefile to skip bundled shell.o/xmalloc.o/xfree.o"
    perl -i -pe 's/^HISTOBJ = history\.o histexpand\.o histfile\.o histsearch\.o shell\.o savestring\.o \\/# wasm32 skip shell.o (bash provides it)\nHISTOBJ = history.o histexpand.o histfile.o histsearch.o savestring.o \\/' lib/readline/Makefile
    perl -i -pe 's/^\s+xmalloc\.o xfree\.o compat\.o\s*$/\t  compat.o/' lib/readline/Makefile
    perl -i -pe 's/^libhistory\.a: \$\(HISTOBJ\) xmalloc\.o xfree\.o$/libhistory.a: \$(HISTOBJ)/' lib/readline/Makefile
    perl -i -pe 's/\$\(AR\) \$\(ARFLAGS\) \$\@ \$\(HISTOBJ\) xmalloc\.o xfree\.o/\$(AR) \$(ARFLAGS) \$\@ \$(HISTOBJ)/' lib/readline/Makefile
fi

# --- Build ---
echo "==> Building bash..."
# bash 5.2.37's Makefile has a parallel-build race (`lib/<subdir>/Makefile`
# vs the top-level link) that produces exit 2 under -jN with no visible
# error. Serial builds fine; ~3 min on an 8-core. Stay with -j1 unless
# bash's own Makefile gets fixed upstream.
# LOCAL_LDFLAGS is configure's per-host link flag: -rdynamic on *-linux*
# hosts, so loadable builtins can call bash's own functions. Bash is built
# without loadable builtins (see the dlopen cache variables above), so it
# exports nothing to modules; -rdynamic would export every bash function
# (3,700 exports, 220 KB more after fork instrumentation).
make -j1 LOCAL_LDFLAGS= 2>&1 | tail -30

BASH_BIN="$SRC_DIR/bash"
if [ ! -f "$BASH_BIN" ]; then
    echo "ERROR: bash binary not found after build" >&2
    exit 1
fi

mkdir -p "$BIN_DIR"
cp "$BASH_BIN" "$BIN_DIR/bash.wasm"
SIZE_BEFORE=$(wc -c < "$BIN_DIR/bash.wasm" | tr -d ' ')
echo "==> Pre-instrumentation size: $(echo "$SIZE_BEFORE" | numfmt --to=iec 2>/dev/null || echo "${SIZE_BEFORE} bytes")"

# --- Optimization and fork instrumentation ---
# Do not run wasm-opt here. Fork instrumentation reads the compiler facts the
# SDK recorded for the functions as linked; optimizing first makes them
# stale, and bash is then instrumented without them, with a larger and more
# conservative plan. The shared installer below instruments the linked
# binary as it is (docs/fork-instrumentation.md, "Optimization around
# instrumentation").
# Install into local-binaries/ (resolver priority 1) and the resolver
# scratch dir when invoked by xtask build-deps / archive-stage.
source "$REPO_ROOT/scripts/install-local-binary.sh"
install_local_binary bash "$BIN_DIR/bash.wasm"

SIZE_AFTER=$(wc -c < "$BIN_DIR/bash.wasm" | tr -d ' ')
echo "==> Final size: $(echo "$SIZE_AFTER" | numfmt --to=iec 2>/dev/null || echo "${SIZE_AFTER} bytes")"

echo ""
echo "==> bash built successfully!"
echo "Binary: $BIN_DIR/bash.wasm"

echo ""
echo "Run with:"
echo "  npx tsx packages/registry/shell/demo/serve.ts -c 'echo hello from bash'"
