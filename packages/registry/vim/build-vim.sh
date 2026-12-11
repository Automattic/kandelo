#!/usr/bin/env bash
set -euo pipefail

# Build Vim 9.1 for wasm32-posix-kernel.
#
# Uses the SDK's wasm32posix-configure wrapper for cross-compilation.
# Resolves ncurses via `cargo xtask build-deps resolve ncurses` — the
# shared library cache (or builds it on miss). See
# docs/package-management.md.
# Applies fork instrumentation so fork+exec works (:!command, filters).
# wasm-fork-instrument auto-discovers fork paths via call-graph
# analysis — no onlylist is needed.
#
# Output: bin/vim.wasm and runtime/ under the resolver work root (beside
# this script when run standalone).

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
source "$REPO_ROOT/scripts/package-build-roots.sh"
kandelo_package_load_source_metadata "$SCRIPT_DIR"
source "$REPO_ROOT/sdk/activate.sh"
VIM_VERSION="$WASM_POSIX_DEP_VERSION"
# shellcheck source=/dev/null
# WHY: two resolves of this recipe can run at once in one checkout (two
# test files missing the cache together). Each keeps its source and build
# tree under its own resolver work root so neither deletes the other's.
# A standalone run keeps them beside this script. bundle-runtime.sh derives
# the same roots, so its runtime/ lands beside vim-src.
kandelo_package_prepare_build_roots "$SCRIPT_DIR" wasm32
SRC_DIR="$KANDELO_PACKAGE_WORK_DIR/vim-src"
BIN_DIR="$KANDELO_PACKAGE_WORK_DIR/bin"
RUNTIME_DIR="$KANDELO_PACKAGE_WORK_DIR/runtime"
# Explicit env wins; else the in-tree sysroot. Keeps neighbour-worktree
# invocations viable (WASM_POSIX_SYSROOT=<other>/sysroot). Same shape as
# build-curl.sh:49.
SYSROOT="${WASM_POSIX_SYSROOT:-$REPO_ROOT/sysroot}"

# Pin the glue to this repo's copy — otherwise the globally-linked SDK
# resolves glue from its own (potentially stale) checkout, which can
# quietly produce binaries missing the __abi_version marker. Matches
# packages/registry/dash/build-dash.sh and packages/registry/git/build-git.sh.
export WASM_POSIX_GLUE_DIR="$REPO_ROOT/libc/glue"

# A resolver caller owns the declared work and output roots. Keep the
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

# ncurses is resolved via cargo xtask build-deps below — no
# pre-flight check needed (the resolve step builds-on-miss if absent).

# Check for wasm-opt (used for -O2 optimization after build).
WASM_OPT="$(command -v wasm-opt 2>/dev/null || true)"
if [ -z "$WASM_OPT" ]; then
    echo "ERROR: wasm-opt not found. Install binaryen." >&2
    exit 1
fi

FORK_INSTRUMENT="$REPO_ROOT/scripts/run-wasm-fork-instrument.sh"

export WASM_POSIX_SYSROOT="$SYSROOT"

# --- Resolve ncurses via the dep cache ---
# `WASM_POSIX_DEP_NCURSES_DIR` is the normal path: ncurses is a declared
# dependency (package.toml), so the build engine builds it first and hands
# the prefix over. The fallback below is for a standalone invocation with no
# engine around it. It must stay a fallback -- when the engine IS running,
# resolving ncurses here races the engine's own ncurses node for the same
# content-addressed entry, and the loser fails with "concurrent cache winner
# differs from staged build".
NCURSES_PREFIX="${WASM_POSIX_DEP_NCURSES_DIR:-}"
if [ -z "$NCURSES_PREFIX" ]; then
    echo "==> Resolving ncurses via cargo xtask build-deps..."
    HOST_TARGET="$(rustc -vV | awk '/^host/ {print $2}')"
    NCURSES_PREFIX="$(cd "$REPO_ROOT" && cargo run -p xtask --target "$HOST_TARGET" --quiet -- build-deps resolve ncurses)"
fi
if [ ! -f "$NCURSES_PREFIX/lib/libncursesw.a" ] || \
   [ ! -f "$NCURSES_PREFIX/lib/libtinfow.a" ] || \
   [ ! -f "$NCURSES_PREFIX/include/termcap.h" ]; then
    echo "ERROR: ncurses at '$NCURSES_PREFIX' must provide libncursesw.a, libtinfow.a, and termcap.h" >&2
    exit 1
fi
echo "==> ncurses at $NCURSES_PREFIX"

# --- Invalidate a configure result that was made against a different ncurses ---
# `configure` bakes $NCURSES_PREFIX into CFLAGS and LDFLAGS as an ABSOLUTE,
# content-addressed path, and records it in both src/auto/config.mk and
# autoconf's own src/auto/config.cache. The prefix changes whenever ncurses'
# cache key changes, which is routine -- several ncurses-6.5-rev8 trees with
# different hashes can coexist on one machine.
#
# Without this, the "configure only if config.mk is absent" test below keeps a
# stale result forever: the resolver hands over a live prefix, the guard above
# passes against it, and the link still runs against the dead one, failing with
# `wasm-ld: error: unable to find library -lncursesw`. Observed 2026-09-14
# against a config.mk eight days old. Re-running configure without clearing
# config.cache does not help either; autoconf refuses outright with "`CFLAGS'
# has changed since the previous run ... run `make distclean' and/or `rm
# auto/config.cache'".
CONFIG_MARKER="$SRC_DIR/.kandelo-vim-config"
expected_config_marker="$NCURSES_PREFIX"
if [ -f "$SRC_DIR/src/auto/config.mk" ] && {
    [ "$(cat "$CONFIG_MARKER" 2>/dev/null || true)" != "$expected_config_marker" ] ||
        ! grep -qx '#define HAVE_TERMCAP_H 1' "$SRC_DIR/src/auto/config.h"
}; then
    echo "==> Refreshing Vim configure results for the declared ncurses"
    rm -f "$SRC_DIR/src/auto/config.mk" "$SRC_DIR/src/auto/config.cache"
fi

# --- Download Vim source ---
kandelo_package_stage_primary_source vim "$SRC_DIR" "$KANDELO_PACKAGE_WORK_DIR"

# Upstream timing defect: an elapsed zero/finite input check must not become
# an indefinite wait. Apply only to the caller-owned, freshly staged source.
patch -d "$SRC_DIR" -p1 < "$SCRIPT_DIR/patches/0001-clamp-expired-input-check.patch"

cd "$SRC_DIR"

# --- Configure ---
if [ ! -f src/auto/config.mk ]; then
    echo "==> Configuring vim for wasm32..."

    # Cross-compilation cache variables — vim's configure runs many tests
    # that can't execute on wasm32 target.
    export vim_cv_toupper_broken=no
    export vim_cv_terminfo=yes
    export vim_cv_tgetent=zero
    # Keep TERMINFO and HAVE_TGETENT in sync. If terminfo is enabled but
    # configure misses tgetent while cross-compiling, Vim falls back to its
    # tiny built-in tgoto() parser, which prints literal "OOPS" for terminfo
    # %p cursor-addressing strings.
    export ac_cv_func_tgetent=yes
    export vim_cv_getcwd_broken=no
    export vim_cv_stat_ignores_slash=no
    export vim_cv_memmove_handles_overlap=yes
    export vim_cv_bcopy_handles_overlap=yes
    export vim_cv_memcpy_handles_overlap=yes
    export vim_cv_timer_create=no
    export vim_cv_timer_create_with_lrt=no

    # Prevent macOS detection — vim uses uname to detect Darwin and
    # enables macOS-specific code (os_macosx) that doesn't compile on wasm32
    export vim_cv_uname_output=Linux
    export vim_cv_uname_m_output=wasm32
    export vim_cv_uname_r_output=6.1.0

    # General cross-compile values
    export ac_cv_func_calloc_0_nonnull=yes
    export ac_cv_func_strerror_r=yes
    export ac_cv_func_strerror_r_char_p=no
    export ac_cv_have_decl_strerror_r=yes
    export ac_cv_header_sys_inotify_h=no

    # Wasm32 type sizes
    export ac_cv_sizeof_long=4
    export ac_cv_sizeof_long_long=8
    export ac_cv_sizeof_unsigned_long=4
    export ac_cv_sizeof_int=4
    export ac_cv_sizeof_size_t=4
    export ac_cv_sizeof_void_p=4
    export ac_cv_sizeof_off_t=8

    # Functions musl doesn't have
    export ac_cv_func_sigaltstack=yes
    export ac_cv_func_getpwuid=yes
    export ac_cv_func_getpwnam=yes
    # Vim's terminal tables use terminfo parameter syntax when
    # vim_cv_terminfo=yes. Force HAVE_TGETENT so Vim uses the linked ncurses
    # tinfo implementation instead of its tiny fallback tgoto(), which only
    # understands classic termcap syntax and visibly returns "OOPS" for
    # cursor-motion entries like %p1/%p2.
    export ac_cv_func_tgetent=yes

    # -gline-tables-only retained for symbolication / debug stack traces.
    # -I<ncurses>/include pulls in the top-level termcap.h and
    # curses.h symlinks the ncurses build emits.
    export CFLAGS="-O2 -gline-tables-only -I$NCURSES_PREFIX/include"
    # The ABI marker needs no linker flag: libc/glue/channel_syscall.c
    # exports it itself (export_name "__abi_version", used, retain), and an
    # export survives gc-sections.
    export LDFLAGS="-L$NCURSES_PREFIX/lib"
    export LIBS="-lncursesw -ltinfow"

    WASM_POSIX_SDK_CONFIG_SITE="$REPO_ROOT/sdk/config.site" \
    CONFIG_SITE="$SCRIPT_DIR/config.site-wasm32-posix" \
    wasm32posix-configure \
        --with-features=normal \
        --with-tlib=tinfow \
        --disable-gui \
        --without-x \
        --disable-gpm \
        --disable-sysmouse \
        --disable-nls \
        --enable-multibyte \
        --disable-netbeans \
        --disable-channel \
        --disable-terminal \
        --disable-sound \
        --disable-canberra \
        --disable-libsodium \
        --disable-smack \
        --disable-selinux \
        --disable-xsmp \
        --disable-xsmp-interact \
        --disable-darwin \
        --with-compiledby="wasm32-posix-kernel" \
        --with-vim-name=vim \
        --with-modified-by="" \
        2>&1 | tail -30

    if ! grep -qx '#define HAVE_TERMCAP_H 1' src/auto/config.h; then
        echo "ERROR: Vim configure could not use termcap.h from '$NCURSES_PREFIX/include'" >&2
        exit 1
    fi

    printf '%s\n' "$expected_config_marker" >"$CONFIG_MARKER"
    echo "==> Configure complete."

fi

# --- Build ---
# First pass: generate auto/osdef.h (make will fail due to sigsetjmp conflict)
if [ ! -f src/auto/osdef.h ]; then
    echo "==> Generating osdef.h..."
    make -j"$(sysctl -n hw.ncpu 2>/dev/null || nproc)" 2>&1 | tail -5 || true
fi

# Patch osdef.h — musl defines sigsetjmp as a macro, so the extern
# declaration in osdef.h conflicts. The osdef.sh script that generates
# this file runs on the host and can't detect the target's macros.
if grep -q 'extern int.*sigsetjmp' src/auto/osdef.h 2>/dev/null; then
    sed -i.bak 's/extern int.*sigsetjmp.*/\/* sigsetjmp is a macro in musl *\//' src/auto/osdef.h
    rm -f src/auto/osdef.h.bak
    echo "==> Patched osdef.h (sigsetjmp macro conflict)"
fi

# Patch osdef.h — ncurses's termcap.h declares tgetent/tgetflag/
# tgetnum/tputs/tgoto with const-qualified args, but osdef.h
# (generated by the host-run osdef.sh against host headers) emits
# non-const externs that conflict once term.c includes <termcap.h>.
# Let the real header provide the prototypes.
if grep -qE '^extern (int|char)[[:space:]]+\**[[:space:]]*(tgetent|tgetnum|tgetflag|tputs|tgoto)\(' src/auto/osdef.h 2>/dev/null; then
    sed -i.bak -E 's#^extern (int|char)[[:space:]]+\**[[:space:]]*(tgetent|tgetnum|tgetflag|tputs|tgoto)\(.*$#/* \2 provided by <termcap.h> */#' src/auto/osdef.h
    rm -f src/auto/osdef.h.bak
    echo "==> Patched osdef.h (termcap extern signatures)"
fi

echo "==> Building vim..."
# Drop the link target so `make` always relinks. The glue
# (channel_syscall.c, which carries __abi_version) is compiled by
# wasm32posix-cc at link time and is not a make dependency, so an ABI
# bump leaves an up-to-date src/vim holding the previous ABI marker.
# Matches build-netcat.sh:171.
rm -f "$SRC_DIR/src/vim"
make -j"$(sysctl -n hw.ncpu 2>/dev/null || nproc)" 2>&1 | tail -30

echo "==> Collecting binary..."
mkdir -p "$BIN_DIR"

if [ ! -f "$SRC_DIR/src/vim" ]; then
    echo "ERROR: vim binary not found after build" >&2
    exit 1
fi

cp "$SRC_DIR/src/vim" "$BIN_DIR/vim.wasm"
SIZE_BEFORE=$(wc -c < "$BIN_DIR/vim.wasm" | tr -d ' ')
echo "==> Pre-instrumentation size: $(echo "$SIZE_BEFORE" | numfmt --to=iec 2>/dev/null || echo "${SIZE_BEFORE} bytes")"

# --- Size optimization + fork instrumentation ---
# Optimizing first produced a smaller instrumented Vim in the ABI 56
# comparison (see docs/fork-instrumentation.md). The rewrite invalidates
# the linked compiler facts, so explicitly plan from the resulting Wasm.
echo "==> Optimizing vim.wasm with wasm-opt -O2..."
"$WASM_OPT" -O2 "$BIN_DIR/vim.wasm" -o "$BIN_DIR/vim.wasm"

echo "==> Applying fork instrumentation..."
"$FORK_INSTRUMENT" "$BIN_DIR/vim.wasm" --no-facts -o "$BIN_DIR/vim.wasm.instr"
mv "$BIN_DIR/vim.wasm.instr" "$BIN_DIR/vim.wasm"

SIZE_AFTER=$(wc -c < "$BIN_DIR/vim.wasm" | tr -d ' ')
echo "==> Final size: $(echo "$SIZE_AFTER" | numfmt --to=iec 2>/dev/null || echo "${SIZE_AFTER} bytes")"

echo ""
echo "==> vim built successfully!"
echo "Binary: $BIN_DIR/vim.wasm"

# Bundle the minimal runtime (~7MB of syntax/ftplugin/etc.) and ship
# it alongside vim.wasm in the release archive. archive_stage packs
# every file under WASM_POSIX_DEP_OUT_DIR, so writing runtime/ into
# the resolver scratch is enough — the resulting tar.zst contains
# vim.wasm + runtime/* and is self-sufficient (consumers don't need
# to re-fetch upstream source to assemble vim.zip).
echo "==> Bundling Vim runtime (for archive)..."
bash "$SCRIPT_DIR/bundle-runtime.sh"

source "$REPO_ROOT/scripts/install-local-binary.sh"
install_local_binary vim "$BIN_DIR/vim.wasm"

# Stage the runtime tree into the resolver scratch so it lands in
# the cache canonical path (and from there, the archive). Outside
# the resolver, $WASM_POSIX_DEP_OUT_DIR is unset and this is a
# no-op — direct invocations of build-vim.sh just leave runtime/
# beside this script.
if [ -n "${WASM_POSIX_DEP_OUT_DIR:-}" ] && [ -d "$RUNTIME_DIR" ]; then
    rm -rf "$WASM_POSIX_DEP_OUT_DIR/runtime"
    cp -R "$RUNTIME_DIR" "$WASM_POSIX_DEP_OUT_DIR/runtime"
    echo "  staged runtime tree into resolver scratch"
fi
