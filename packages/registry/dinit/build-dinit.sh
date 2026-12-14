#!/usr/bin/env bash
# Build dinit (https://github.com/davmac314/dinit) for wasm32-posix.
# dinit is a service supervisor / init system. We use it to supervise
# service-demo VFS images so the demos boot via real init mechanics
# (per-service config files, dependency resolution, fail-fast on
# upstream failures) rather than JS-side orchestration.
#
# Output: the resolver-owned package output root (or bin/ for a direct build).
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
source "$REPO_ROOT/scripts/package-build-roots.sh"
kandelo_package_load_source_metadata "$SCRIPT_DIR"
# shellcheck source=/dev/null
source "$REPO_ROOT/sdk/activate.sh"
# shellcheck source=/dev/null
source "$REPO_ROOT/scripts/wasm-artifact-guards.sh"
kandelo_package_prepare_build_roots "$SCRIPT_DIR" wasm32
WORK_DIR="$KANDELO_PACKAGE_WORK_DIR"
SRC_DIR="$WORK_DIR/dinit-src"
BIN_DIR="$WORK_DIR/bin"
DINIT_VERSION="$WASM_POSIX_DEP_VERSION"
DINIT_VERSION="${DINIT_VERSION#v}"
SOURCE_URL="$WASM_POSIX_DEP_SOURCE_URL"
SOURCE_SHA256="$WASM_POSIX_DEP_SOURCE_SHA256"
VERIFIED_SOURCE_DIR="${WASM_POSIX_DEP_SOURCE_DIR:-}"

if [ -n "${WASM_POSIX_DEP_WORK_DIR:-}" ] && [ -n "${WASM_POSIX_DEP_OUT_DIR:-}" ]; then
    export WASM_POSIX_INSTALL_LOCAL_MIRROR=0
    export WASM_POSIX_INSTALL_FORK_INSTRUMENTATION=auto
fi

# --- Prerequisites ---
if ! command -v wasm32posix-c++ &>/dev/null; then
    echo "ERROR: wasm32posix-c++ not found after activating the worktree SDK." >&2
    exit 1
fi

export WASM_POSIX_DEP_WORK_DIR="$WORK_DIR"
LIBCXX_PREFIX="${WASM_POSIX_DEP_LIBCXX_DIR:-}"
if [ -z "$LIBCXX_PREFIX" ]; then
    echo "==> Resolving libcxx via cargo xtask build-deps..."
    HOST_TARGET="$(rustc -vV | awk '/^host/ {print $2}')"
    LIBCXX_PREFIX="$(
        cd "$REPO_ROOT" && cargo run -p xtask --target "$HOST_TARGET" \
            --quiet -- build-deps --arch wasm32 resolve libcxx
    )"
fi
[ -f "$LIBCXX_PREFIX/lib/libc++.a" ] || {
    echo "ERROR: libcxx resolve missing libc++.a at $LIBCXX_PREFIX" >&2
    exit 1
}
[ -f "$LIBCXX_PREFIX/lib/libc++abi.a" ] || {
    echo "ERROR: libcxx resolve missing libc++abi.a at $LIBCXX_PREFIX" >&2
    exit 1
}
[ -d "$LIBCXX_PREFIX/include/c++/v1" ] || {
    echo "ERROR: libcxx resolve missing include/c++/v1 at $LIBCXX_PREFIX" >&2
    exit 1
}
export WASM_POSIX_DEP_LIBCXX_DIR="$LIBCXX_PREFIX"
SYSROOT="$(
    kandelo_package_prepare_private_sysroot dinit "$REPO_ROOT/sysroot" libcxx
)"
export WASM_POSIX_SYSROOT="$SYSROOT"

if [ ! -f "$SYSROOT/lib/libc++.a" ]; then
    echo "ERROR: libc++.a not found in $SYSROOT/lib/" >&2
    echo "       Resolve the declared libcxx dependency first." >&2
    exit 1
fi

# --- Stage resolver-verified source into mutable work ---
if [ ! -d "$SRC_DIR" ]; then
    echo "==> Staging verified dinit $DINIT_VERSION source..."
    kandelo_package_stage_verified_source dinit "$SRC_DIR" \
        "$VERIFIED_SOURCE_DIR" "$SOURCE_URL" "$SOURCE_SHA256" "$WORK_DIR"
fi

cd "$SRC_DIR"

# Apply every patch under patches/ in lexical order. Patches:
#   0001 — Wasm SjLj/pselect noexcept compatibility. Clang lowers Wasm
#          setjmp/longjmp to an exception transfer; dasynq's pselect backend
#          places the sigsetjmp landing pad inside pull_events() but marks that
#          function noexcept, so a SIGCHLD reaches std::terminate before the
#          landing pad can consume the longjmp. Remove only that noexcept.
#   0002 — posix_spawn fast path for simple service launches, so dinit does not
#          pay the fork continuation-replay per service (see the patch header).
#   0003 — Backport of upstream 5433c9e: a service required again while its
#          stop only waits for its dependents returns to started with the
#          process it has, instead of launching a second copy.
#   0004 — Upstream bug fix: a service required again while its stop cannot be
#          interrupted re-acquires the dependencies it released, so they start
#          again instead of leaving it STARTING forever. Needs 0003 (see the
#          patch headers).
#
# Apply with patch(1), not `git apply`: the staged source lives inside this
# (gitignored) repo subtree, where `git apply` resolves against the parent
# repo index and silently no-ops on the untracked staged files. patch(1)
# operates directly on the files in $SRC_DIR with no git/index context.
echo "==> Applying dinit patches..."
for PATCH_FILE in "$SCRIPT_DIR"/patches/*.patch; do
    [ -e "$PATCH_FILE" ] || continue
    if patch -p1 -R --dry-run -f < "$PATCH_FILE" >/dev/null 2>&1; then
        echo "    $(basename "$PATCH_FILE") already applied"
    elif patch -p1 --dry-run -f < "$PATCH_FILE" >/dev/null 2>&1; then
        patch -p1 < "$PATCH_FILE" >/dev/null
        echo "    applied $(basename "$PATCH_FILE")"
    else
        echo "ERROR: $(basename "$PATCH_FILE") does not apply cleanly" >&2
        exit 1
    fi
done

HOST_CXX="${CXX_FOR_BUILD:-c++}"
if [ -n "${NIX_CC_FOR_BUILD:-}" ] \
    && [ -x "$NIX_CC_FOR_BUILD/bin/c++" ]; then
    HOST_CXX="$NIX_CC_FOR_BUILD/bin/c++"
fi

# --- Configure ---
# dinit's build is driven by mconfig (a make-included config file). We
# generate one by hand for the cross-compile rather than running
# ./configure (which probes the host system, not the wasm sysroot).
echo "==> Generating mconfig for wasm32-posix..."
cat > mconfig <<EOF
# Cross-compile config for wasm32-posix-kernel.
# Generated by build-dinit.sh; do not commit.

# Target toolchain (cross-compile to wasm32-posix)
CXX = wasm32posix-c++
CC = wasm32posix-cc

# Host toolchain — used by build/tools/mconfig-gen and any other generator
# binary that runs on the developer machine. Prefer Nix's declared build
# compiler when the dev shell exposes one; otherwise use the caller's compiler
# or the platform c++ default.
CXX_FOR_BUILD = $HOST_CXX
CXXFLAGS_FOR_BUILD = -std=c++14 -O1
CPPFLAGS_FOR_BUILD =
LDFLAGS_FOR_BUILD =

# Target flags. dinit uses C++ exceptions in both its supervisor and client
# tools. Compile all targets with the WebAssembly exception model so normal
# service-description and connection errors stay inside dinit's catch paths.
# Add the libc++ include path explicitly since the wasm32posix toolchain does
# not auto-include it; the library is picked up at link time via -lc++
# -lc++abi.
CPPFLAGS = -D_POSIX_C_SOURCE=200809L -isystem $SYSROOT/include/c++/v1
CXXFLAGS = -std=c++14 -O2 -Wall -Wextra -fwasm-exceptions
CFLAGS = -O2 -Wall

# Link flags (target). Explicit -L because the SDK wrapper does not
# auto-add the sysroot lib path during link.
LDFLAGS_BASE = -L$SYSROOT/lib -lc++ -lc++abi

# Path/install
SBINDIR = /sbin
MANDIR = /usr/share/man

# Service defaults — the build Makefile passes these to mconfig-gen
# unconditionally. If empty, the generated #define expands to nothing
# at use sites, breaking compilation. Set them explicitly to dinit's
# documented defaults.
DEFAULT_AUTO_RESTART = ON_FAILURE
DEFAULT_START_TIMEOUT = 60
DEFAULT_STOP_TIMEOUT = 10

# dinit features
# Skip cgroup support (Linux-specific, not in kandelo).
SUPPORT_CGROUPS = 0
# Skip capability support (Linux-specific).
SUPPORT_CAPABILITIES = 0
# pselect-based event loop (most portable; epoll is Linux-only and we
# don't want to assume our wasm-kernel's epoll is feature-complete for
# dasynq's needs at this point).
USE_LIBSELECT_EV = 1
# No utmp updating (no wtmp/utmp in our environment).
DISABLE_UTMPX = 1

# Linker
LDFLAGS = \$(LDFLAGS_BASE)
EOF

# --- Build ---
echo "==> Building dinit (this may take a minute)..."
make clean 2>&1 | tail -5 || true
make -j"$(sysctl -n hw.ncpu 2>/dev/null || nproc)" 2>&1 | tail -30

# --- Collect binaries ---
echo "==> Collecting binaries..."
mkdir -p "$BIN_DIR"
for binary in dinit dinitctl dinitcheck; do
    if [ -f "src/$binary" ]; then
        cp "src/$binary" "$BIN_DIR/$binary.wasm"
        ls -la "$BIN_DIR/$binary.wasm"
    else
        echo "WARNING: src/$binary not found"
    fi
done

# --- Fork instrumentation for fork support ---
# dinit forks once per service to launch each daemon (fork()+execvp()
# pattern). Without wasm-fork-instrument wrapping kernel_fork, the child wasm
# instance re-runs main() from scratch and always dispatches the FIRST
# service in dinit's start order — every fork's child ends up as the
# first service, no matter which service dinit thinks it's launching.
#
# wasm-fork-instrument instruments callers up the chain to kernel_fork so
# the host can save/restore the call stack across fork: child resumes
# from the fork point with all locals intact, exec's the right binary.
# Same pattern as nginx/php-fpm/bash. Apply only to dinit (the only
# binary that forks); dinitctl and dinitcheck don't need it.
FORK_INSTRUMENT="$REPO_ROOT/scripts/run-wasm-fork-instrument.sh"
echo "==> Applying wasm-fork-instrument to dinit.wasm..."
"$FORK_INSTRUMENT" "$BIN_DIR/dinit.wasm" -o "$BIN_DIR/dinit.wasm.instr"
mv "$BIN_DIR/dinit.wasm.instr" "$BIN_DIR/dinit.wasm"
ls -la "$BIN_DIR/dinit.wasm"

# Install the three declared members into the caller-owned package output.
source "$REPO_ROOT/scripts/install-local-binary.sh"
install_local_binary dinit "$BIN_DIR/dinit.wasm" dinit.wasm
install_local_binary dinit "$BIN_DIR/dinitctl.wasm" dinitctl.wasm
install_local_binary dinit "$BIN_DIR/dinitcheck.wasm" dinitcheck.wasm

echo "==> dinit build complete"
