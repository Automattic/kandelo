#!/usr/bin/env bash
set -euo pipefail

# Build dash 0.5.12 for wasm32-posix-kernel.
#
# Uses the SDK's wasm32posix-configure wrapper for cross-compilation.
# Output: packages/registry/dash/bin/dash.wasm for a direct build, or the
# resolver-owned WASM_POSIX_DEP_OUT_DIR.

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
source "$REPO_ROOT/scripts/package-build-roots.sh"
kandelo_package_load_source_metadata "$SCRIPT_DIR"
# shellcheck source=/dev/null
kandelo_package_prepare_build_roots "$SCRIPT_DIR" wasm32
WORK_DIR="$KANDELO_PACKAGE_WORK_DIR"
SRC_DIR="$WORK_DIR/dash-src"
BIN_DIR="$WORK_DIR/bin"
SYSROOT="$REPO_ROOT/sysroot"
DASH_VERSION="$WASM_POSIX_DEP_VERSION"
SOURCE_URL="$WASM_POSIX_DEP_SOURCE_URL"
SOURCE_SHA256="$WASM_POSIX_DEP_SOURCE_SHA256"
VERIFIED_SOURCE_DIR="${WASM_POSIX_DEP_SOURCE_DIR:-}"
SOURCE_MARKER="$SRC_DIR/.kandelo-dash-source"

# A resolver/Formula caller owns the declared work and output roots. Keep the
# reviewed checkout read-only and suppress the developer-only local mirror.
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

# --- Stage verified dash source ---
expected_source_marker="$(printf '%s\n%s\n%s' \
    "$DASH_VERSION" "$SOURCE_URL" "$SOURCE_SHA256")"
if [ -d "$SRC_DIR" ] && \
   [ "$(cat "$SOURCE_MARKER" 2>/dev/null || true)" != "$expected_source_marker" ]; then
    rm -rf "$SRC_DIR" "$BIN_DIR"
fi
if [ ! -d "$SRC_DIR" ]; then
    echo "==> Staging verified dash $DASH_VERSION source..."
    kandelo_package_stage_verified_source dash "$SRC_DIR" \
        "$VERIFIED_SOURCE_DIR" "$SOURCE_URL" "$SOURCE_SHA256" "$WORK_DIR"
    # Kandelo patches (packages/registry/dash/patches): see each file's
    # comment for why.
    for patch in "$SCRIPT_DIR"/patches/*.patch; do
        kandelo_package_git_apply_patch "$SRC_DIR" "$patch"
    done
    printf '%s\n' "$expected_source_marker" >"$SOURCE_MARKER"
fi

cd "$SRC_DIR"

# --- Configure ---
if [ ! -f Makefile ]; then
    echo "==> Configuring dash for wasm32..."

    # Cross-compilation can't run test programs, so link-based checks fail.
    # Override with correct results for musl on wasm32.
    wasm32posix-configure \
        --with-libedit=no \
        ac_cv_func_fnmatch_works=yes \
        ac_cv_func_strtod=yes \
        ac_cv_func_strtoimax=yes \
        ac_cv_func_strtoumax=yes \
        ac_cv_func_killpg=yes \
        ac_cv_func_signal=yes \
        ac_cv_func_sysconf=yes \
        ac_cv_func_strchrnul=yes \
        ac_cv_func_strsignal=yes \
        ac_cv_func_fnmatch=yes \
        ac_cv_func_bsearch=yes \
        ac_cv_func_getpwnam=yes \
        ac_cv_func_getrlimit=yes \
        ac_cv_func_isdigit=yes \
        ac_cv_func_mempcpy=no \
        ac_cv_func_sigsetmask=no \
        ac_cv_func_bsd_signal=no \
        ac_cv_func_imaxdiv=yes \
        ac_cv_func_open64=no \
        ac_cv_func_stat64=no \
        ac_cv_have_decl_stat64=no \
        ac_cv_func_glob64=no \
        dash_cv_type_rlim_t=long\ long \
        2>&1 | tail -20

    echo "==> Configure complete."
fi

# --- Fix signal name table ---
# mksignames runs on the build host and generates signames.c using macOS
# signal numbers (e.g., SIGUSR1=30). Replace with Linux/wasm32 numbers.
#
# We must write signames.c AFTER make would regenerate it. The Makefile rule
#   signames.c: mksignames
#       ./mksignames
# causes a pre-patched signames.c to be overwritten during make because
# mksignames is built during the same make run (via BUILT_SOURCES) and ends
# up with a newer mtime than the patched file. Two-pass build: run make
# once to generate mksignames and the (wrong) signames.c, then patch
# signames.c, bump its mtime so it beats mksignames, then rebuild.
#
# Dropping signames.o and the dash binary forces the linker to re-run with
# our patched signames.c.
echo "==> First build (generates mksignames + macOS-numbered signames.c)..."
make -j"$(sysctl -n hw.ncpu 2>/dev/null || nproc)" 2>&1 | tail -5

echo "==> Patching signames.c for Linux/wasm32 signal numbers..."
cat > src/signames.c << 'SIGEOF'
/* Linux/wasm32 signal names — generated from musl bits/signal.h.
   The host-generated version has macOS signal numbers which are wrong
   for wasm32 (e.g., SIGUSR1=30 on macOS vs 10 on Linux). */

#include <signal.h>

const char *const signal_names[NSIG + 1] = {
    "EXIT",     /*  0 */
    "HUP",      /*  1 */
    "INT",      /*  2 */
    "QUIT",     /*  3 */
    "ILL",      /*  4 */
    "TRAP",     /*  5 */
    "ABRT",     /*  6 */
    "BUS",      /*  7 */
    "FPE",      /*  8 */
    "KILL",     /*  9 */
    "USR1",     /* 10 */
    "SEGV",     /* 11 */
    "USR2",     /* 12 */
    "PIPE",     /* 13 */
    "ALRM",     /* 14 */
    "TERM",     /* 15 */
    "STKFLT",   /* 16 */
    "CHLD",     /* 17 */
    "CONT",     /* 18 */
    "STOP",     /* 19 */
    "TSTP",     /* 20 */
    "TTIN",     /* 21 */
    "TTOU",     /* 22 */
    "URG",      /* 23 */
    "XCPU",     /* 24 */
    "XFSZ",     /* 25 */
    "VTALRM",   /* 26 */
    "PROF",     /* 27 */
    "WINCH",    /* 28 */
    "IO",       /* 29 */
    "PWR",      /* 30 */
    "SYS",      /* 31 */
    /* entries 32..NSIG are implicitly zero-initialized (NULL) */
};
SIGEOF

# Ensure signames.c is newer than mksignames so `make` won't regenerate it.
touch src/signames.c

# --- Rebuild with patched signames.c ---
echo "==> Rebuilding with patched signames.c..."
rm -f src/signames.o src/dash
make -j"$(sysctl -n hw.ncpu 2>/dev/null || nproc)" 2>&1 | tail -10

DASH_BIN="$SRC_DIR/src/dash"
if [ ! -f "$DASH_BIN" ]; then
    echo "ERROR: dash binary not found after build" >&2
    exit 1
fi

echo "==> dash built successfully!"

# Copy to bin/ with .wasm extension (consistent with coreutils/grep/sed, needed for Vite)
mkdir -p "$BIN_DIR"
cp "$DASH_BIN" "$BIN_DIR/dash.wasm"

# Install the declared dash artifact into local-binaries/ so the resolver picks
# it up as an override. Guest images create `/bin/sh` as a VFS-level shell link;
# there is no separate resolver `sh.wasm` package artifact.
source "$REPO_ROOT/scripts/install-local-binary.sh"
install_local_binary dash "$BIN_DIR/dash.wasm"

ls -lh "$BIN_DIR/dash.wasm"
echo ""
echo "Run with:"
echo "  npx tsx packages/registry/shell/demo/serve.ts"
