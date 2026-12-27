#!/usr/bin/env bash
set -euo pipefail

# Build libc++, libc++abi, and libunwind for wasm32 or wasm64 from LLVM source.
#
# As of revision 2, LLVM libunwind is built alongside libcxx + libcxxabi
# and statically linked into libc++abi.a (via the three-flag combo:
# LIBCXXABI_USE_LLVM_UNWINDER + LIBCXXABI_ENABLE_STATIC_UNWINDER +
# LIBCXXABI_STATICALLY_LINK_UNWINDER_IN_STATIC_LIBRARY). Consumers can
# therefore link `-lc++ -lc++abi` and have `_Unwind_*` symbols resolved
# without naming `-lunwind` separately. C++ throw/catch propagates
# end-to-end through the wasm exception-handling proposal.
#
# Honors the dep-resolver build-script contract (see
# docs/package-management.md). When invoked via
# `cargo xtask build-deps resolve libcxx`, these env vars are set by
# the resolver:
#
#     WASM_POSIX_DEP_OUT_DIR        # where to install (lib/, include/c++/v1/)
#     WASM_POSIX_DEP_VERSION        # exact LLVM version from flake.nix (e.g. "23.1.3")
#     WASM_POSIX_DEP_TARGET_ARCH    # "wasm32" or "wasm64"
#
# Prerequisites:
#   - scripts/dev-shell.sh / flake.nix, which provides:
#       LLVM_PREFIX, LLVM_VERSION,
#       WASM_POSIX_LLVM_LIBCXX_SOURCE, WASM_POSIX_LLVM_LIBUNWIND_SOURCE
#   - CMake
#   - kandelo sysroot built (bash build.sh)
#
# Output layout:
#   $WASM_POSIX_DEP_OUT_DIR/
#     lib/libc++.a
#     lib/libc++abi.a              ← bundles libunwind contents
#     include/c++/v1/__config_site
#     include/c++/v1/...           ← staged by the Nix-provided libcxx source build

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
# shellcheck source=/dev/null
source "$REPO_ROOT/sdk/activate.sh"

# --- Inputs from resolver ---
LLVM_VERSION_EXPECTED="${WASM_POSIX_DEP_VERSION:?WASM_POSIX_DEP_VERSION not set (must be invoked via cargo xtask build-deps resolve)}"
INSTALL_DIR="${WASM_POSIX_DEP_OUT_DIR:?WASM_POSIX_DEP_OUT_DIR not set (must be invoked via cargo xtask build-deps resolve)}"
ARCH="${WASM_POSIX_DEP_TARGET_ARCH:-wasm32}"

case "$ARCH" in
    wasm32)
        SYSROOT="${WASM_POSIX_SYSROOT:-$REPO_ROOT/sysroot}"
        WASM_TARGET="wasm32-unknown-unknown"
        SIZEOF_VOID_P=4
        ;;
    wasm64)
        SYSROOT="${WASM_POSIX_SYSROOT:-$REPO_ROOT/sysroot64}"
        WASM_TARGET="wasm64-unknown-unknown"
        SIZEOF_VOID_P=8
        ;;
    *)
        echo "Error: unsupported arch '$ARCH'. Use wasm32 or wasm64." >&2
        exit 1
        ;;
esac

LLVM_PREFIX="${LLVM_PREFIX:?LLVM_PREFIX not set. Run this build through scripts/dev-shell.sh so flake.nix supplies LLVM.}"
LLVM_VERSION_ACTUAL="${LLVM_VERSION:?LLVM_VERSION not set. Run this build through scripts/dev-shell.sh so flake.nix declares the LLVM version.}"
NIX_LIBCXX_SOURCE="${WASM_POSIX_LLVM_LIBCXX_SOURCE:?WASM_POSIX_LLVM_LIBCXX_SOURCE not set. Run this build through scripts/dev-shell.sh.}"
NIX_LIBUNWIND_SOURCE="${WASM_POSIX_LLVM_LIBUNWIND_SOURCE:?WASM_POSIX_LLVM_LIBUNWIND_SOURCE not set. Run this build through scripts/dev-shell.sh.}"
LLVM_CLANG="$LLVM_PREFIX/bin/clang"
LLVM_AR="$LLVM_PREFIX/bin/llvm-ar"
LLVM_RANLIB="$LLVM_PREFIX/bin/llvm-ranlib"
LLVM_NM="$LLVM_PREFIX/bin/llvm-nm"

if [ "$LLVM_VERSION_ACTUAL" != "$LLVM_VERSION_EXPECTED" ]; then
    echo "ERROR: libcxx package version ($LLVM_VERSION_EXPECTED) does not match flake LLVM_VERSION ($LLVM_VERSION_ACTUAL)." >&2
    echo "       Update packages/registry/libcxx/package.toml and libcxx dependents with the exact Nix LLVM version." >&2
    exit 1
fi

if [ ! -x "$LLVM_CLANG" ]; then
    echo "ERROR: clang not found at $LLVM_CLANG. Run through scripts/dev-shell.sh." >&2
    exit 1
fi

HOST_LLVM_VERSION="$("$LLVM_CLANG" --version | grep -oE '[0-9]+\.[0-9]+\.[0-9]+' | head -1)"
if [ "$HOST_LLVM_VERSION" != "$LLVM_VERSION_EXPECTED" ]; then
    echo "ERROR: clang version ($HOST_LLVM_VERSION) does not match libcxx package version ($LLVM_VERSION_EXPECTED)." >&2
    echo "       Run through scripts/dev-shell.sh so the compiler and libcxx sources come from the same Nix LLVM package." >&2
    exit 1
fi

if [ ! -f "$NIX_LIBCXX_SOURCE/runtimes/CMakeLists.txt" ] ||
        [ ! -d "$NIX_LIBCXX_SOURCE/libcxx" ] ||
        [ ! -d "$NIX_LIBCXX_SOURCE/libcxxabi" ]; then
    echo "ERROR: Nix libcxx source is incomplete at $NIX_LIBCXX_SOURCE" >&2
    echo "       Expected runtimes/, libcxx/, and libcxxabi/ from flake.nix's llvmPackages_23.libcxx.src." >&2
    exit 1
fi

if [ ! -d "$NIX_LIBUNWIND_SOURCE/libunwind" ]; then
    echo "ERROR: Nix libunwind source is incomplete at $NIX_LIBUNWIND_SOURCE" >&2
    echo "       Expected libunwind/ from flake.nix's llvmPackages_23.libunwind.src." >&2
    exit 1
fi

# WHY: two resolves of this recipe can run at once in one checkout. Each
# keeps its source and build trees under its own resolver work root so
# neither's `rm -rf` deletes the other's. A run without one keeps them
# beside this script.
WORK_DIR="${WASM_POSIX_DEP_WORK_DIR:-$SCRIPT_DIR}"
BUILD_DIR="$WORK_DIR/build-${ARCH}"
# Assembled source tree lives OUTSIDE the build dirs so both the default
# (static, non-PIC) build and the position-independent build below can share it
# without one build's `rm -rf` deleting the other's source.
LLVM_SRC_DIR="$WORK_DIR/llvm-source-${ARCH}"

# --- Verify prerequisites ---
if [ ! -f "$SYSROOT/lib/libc.a" ]; then
    if [ "$ARCH" = "wasm64" ]; then
        echo "ERROR: sysroot64 not found at $SYSROOT. Run: bash scripts/build-musl.sh --arch wasm64posix" >&2
    else
        echo "ERROR: sysroot not found at $SYSROOT. Run: bash build.sh" >&2
    fi
    exit 1
fi

if ! command -v cmake &>/dev/null; then
    echo "ERROR: cmake not found. Run through scripts/dev-shell.sh." >&2
    exit 1
fi

# --- Build ---
echo "==> Building libc++ and libc++abi for ${ARCH}..."

# Base wasm compile flags — no C++ header paths here; CMake manages its own
# generated headers for the runtimes build.
# Modern wasm-EH lowering (commit 9 of the fork-instrument mega-PR).
# Empirical: this LLVM line's `-wasm-use-legacy-eh` default is `true`, so we
# must pass `=false` explicitly to get modern `try_table`/`catch_ref`
# lowering — just dropping the earlier `=true` override leaves the
# toolchain on legacy `try`/`catch`. libcxxabi's
# `__cxa_throw`/`_Unwind_RaiseException` machinery now compiles
# against the modern ABI; consumers linking against this libcxx
# archive must also compile with `-wasm-use-legacy-eh=false` (the
# SDK's `compileFlags` was updated in lock-step).
#
# -fwasm-exceptions makes the backend keep libc++'s own catch handlers and
# unwinding cleanups. -fexceptions alone only reaches the front end: the
# SjLj flag selects the Wasm exception model, but without -fwasm-exceptions
# the backend lowers every invoke to a call and deletes its landing pad, so
# an exception crossing libc++ code skipped its destructors and handlers
# (std::call_once never reset its flag after a throwing call). The SDK
# driver passes the same flag to every compile (docs/sdk-guide.md, "C++
# exceptions").
#
# LLVM records source/compilation paths in archive members. The worktree
# mapping covers sysroot paths. The assembled sources, both variant build
# directories, and the generated smoke source live under WORK_DIR: beside this
# script (inside REPO_ROOT) for a direct run, or under the resolver work root,
# whose path carries a per-build PID. This recipe compiles with raw clang, so
# the SDK wrapper's automatic work-root map does not apply; map it here, after
# the worktree map so it wins where the two overlap. Without these, libc++abi.a
# and every side module absorbing it differ by the caller's paths.
REPRODUCIBLE_PREFIX_MAPS="-ffile-prefix-map=${REPO_ROOT}=/usr/src/kandelo -fdebug-prefix-map=${REPO_ROOT}=/usr/src/kandelo -fmacro-prefix-map=${REPO_ROOT}=/usr/src/kandelo"
if [ -n "${WASM_POSIX_DEP_WORK_DIR:-}" ]; then
    REPRODUCIBLE_PREFIX_MAPS="${REPRODUCIBLE_PREFIX_MAPS} -ffile-prefix-map=${WORK_DIR}=/usr/src/kandelo-build/libcxx -fdebug-prefix-map=${WORK_DIR}=/usr/src/kandelo-build/libcxx -fmacro-prefix-map=${WORK_DIR}=/usr/src/kandelo-build/libcxx"
fi
WASM_C_FLAGS="--target=${WASM_TARGET} -matomics -mbulk-memory -mexception-handling -mllvm -wasm-enable-sjlj -mllvm -wasm-use-legacy-eh=false -fexceptions -fwasm-exceptions -fno-trapping-math --sysroot=${SYSROOT} -O2 -DNDEBUG ${REPRODUCIBLE_PREFIX_MAPS}"

# Start with a fresh source tree so a cache-miss rebuild does not mix old + new
# artifacts. (Each build dir is cleaned by build_libcxx_variant below.)
rm -rf "$LLVM_SRC_DIR"

# Assemble the monorepo-shaped source tree expected by runtimes/CMakeLists.txt
# from exact Nix source derivations. Nix's libcxx source carries runtimes/,
# libcxx/, libcxxabi/, and shared CMake support; libunwind is exposed as a
# smaller separate source derivation. Keep runtimes/ itself as a real directory:
# CMake checks siblings via runtimes/../libunwind, and if runtimes is a symlink
# that `..` resolves inside the Nix libcxx source instead of this overlay tree.
mkdir -p "$LLVM_SRC_DIR"
for entry in cmake libc llvm third-party; do
    if [ -e "$NIX_LIBCXX_SOURCE/$entry" ]; then
        ln -s "$NIX_LIBCXX_SOURCE/$entry" "$LLVM_SRC_DIR/$entry"
    fi
done
mkdir -p "$LLVM_SRC_DIR/runtimes"
for entry in "$NIX_LIBCXX_SOURCE/runtimes"/*; do
    [ -e "$entry" ] || continue
    ln -s "$entry" "$LLVM_SRC_DIR/runtimes/$(basename "$entry")"
done
# libcxx, libcxxabi and libunwind receive the patches below. Dereference
# them into writable private files rather than patching the immutable Nix
# derivations. libcxx and libcxxabi are copied whole so CMake's relative
# paths (src/../include) resolve inside the patched copies. Only their test
# suites, which this recipe never configures (LIBCXX_INCLUDE_TESTS=OFF,
# LIBCXXABI_INCLUDE_TESTS=OFF), stay links to the Nix source.
# Only libcxx/, libcxxabi/ and libunwind/ are private writable copies; a
# future patch to another tree must copy that tree here too.
for tree in libcxx libcxxabi; do
    mkdir -p "$LLVM_SRC_DIR/$tree"
    for entry in "$NIX_LIBCXX_SOURCE/$tree"/* "$NIX_LIBCXX_SOURCE/$tree"/.[!.]*; do
        [ -e "$entry" ] || continue
        if [ "$(basename "$entry")" = test ]; then
            ln -s "$entry" "$LLVM_SRC_DIR/$tree/test"
        else
            cp -RL "$entry" "$LLVM_SRC_DIR/$tree/"
        fi
    done
    chmod -R u+w "$LLVM_SRC_DIR/$tree"
done
cp -RL "$NIX_LIBUNWIND_SOURCE/libunwind" "$LLVM_SRC_DIR/libunwind"
chmod -R u+w "$LLVM_SRC_DIR/libunwind"

NPROC="$(sysctl -n hw.ncpu 2>/dev/null || nproc)"

# Select the VM unwinder backend without native register assembly, the
# musl locale support for libc++ and libc++abi's __cxa_thread_atexit on
# musl, and keep the PIC build importing __cpp_exception (see
# patches/README.md). Patch only the private source copies;
# source derivations and the checkout stay immutable.
for patch_file in "$SCRIPT_DIR"/patches/*.patch; do
    patch --fuzz=0 -p1 -d "$LLVM_SRC_DIR" < "$patch_file"
done

# Configure + build libc++/libc++abi/libunwind into <build_dir> with the given
# compile-flags string (plus any extra cmake args). Factored so the default
# static archives and the position-independent variant (below) share ONE cmake
# recipe and cannot drift apart.
# The KandeloCallTypes compiler plugin: libc++, libc++abi and libunwind
# objects carry the `kandelo.calltypes` facts fork instrumentation reads,
# like every object the SDK compiles (docs/sdk-guide.md, "Compiler facts for
# fork instrumentation"). This recipe drives clang directly, so ask the SDK
# for the plugin built for this exact compiler and pass the SDK's flags.
CALLTYPES_PLUGIN="$(bash "$REPO_ROOT/scripts/calltypes-plugin.sh" "$LLVM_CLANG")"
CALLTYPES_FLAGS="-Xclang -fsanitize=cfi-icall -Xclang -fsanitize-trap=cfi-icall -Xclang -flto-unit -Xclang -fwhole-program-vtables -Xclang -load -Xclang $CALLTYPES_PLUGIN -Xclang -add-plugin -Xclang kandelo-fncasts -fpass-plugin=$CALLTYPES_PLUGIN"

# Every emitted object must target this archive's Wasm address width.
# Checking the container alone misses native assembly members that wasm-ld
# warns about and ignores, leaving a contaminated archive looking usable.
check_libcxx_archive() {
    local archive="$1" expected_arch="$2" report="$3"
    if ! "$LLVM_PREFIX/bin/llvm-readobj" --file-headers "$archive" > "$report" 2>&1; then
        echo "ERROR: cannot inspect libc++ archive: $archive" >&2
        cat "$report" >&2
        return 1
    fi
    awk -v expected_arch="$expected_arch" '
        /^File: / { member = $0 }
        /^Format: / {
            objects++
            if ($0 != "Format: WASM") {
                print member ": expected Wasm object, found " $0 > "/dev/stderr"
                invalid = 1
            }
        }
        /^Arch: / {
            architectures++
            if ($0 != "Arch: " expected_arch) {
                print member ": expected " expected_arch ", found " $0 > "/dev/stderr"
                invalid = 1
            }
        }
        END { exit (!objects || objects != architectures || invalid) }
    ' "$report"
}

# libc++abi must define __cxa_thread_atexit, which the C++ ABI calls to
# register thread_local destructors; musl does not provide it. LLVM 23
# guards the definition by OS (patches/0003), and a guard that excludes
# Kandelo still compiles cxa_thread_atexit.cpp into an empty object, so
# the archive looks complete until a consumer fails to link.
check_libcxxabi_thread_atexit() {
    local archive="$1" report="$2"
    if ! "$LLVM_NM" --defined-only --extern-only "$archive" > "$report" 2>&1; then
        echo "ERROR: cannot list libc++abi symbols: $archive" >&2
        cat "$report" >&2
        return 1
    fi
    if ! grep -Eq '^[0-9a-fA-F]* *[TW] __cxa_thread_atexit$' "$report"; then
        echo "ERROR: $archive does not define __cxa_thread_atexit;" \
            "thread_local destructors would not link (see patches/0003)" >&2
        return 1
    fi
}

# The C++ exception tag must have one identity per process. Side modules
# statically link the PIC archives, which both carry libunwind's members,
# so neither may define __cpp_exception: each side module must import the
# process's canonical tag. LLVM 23's libunwind defines it unconditionally
# (patches/0004). The non-PIC libc++abi.a keeps upstream's definition,
# which gives a C++ main program its tag.
check_cpp_exception_tag() {
    local archive="$1" expectation="$2" report="$3"
    if ! "$LLVM_NM" --defined-only --extern-only "$archive" > "$report" 2>&1; then
        echo "ERROR: cannot list C++ runtime symbols: $archive" >&2
        cat "$report" >&2
        return 1
    fi
    if grep -Eq '^[0-9a-fA-F]* *[A-Za-z] __cpp_exception$' "$report"; then
        if [ "$expectation" = imported ]; then
            echo "ERROR: $archive defines __cpp_exception; side modules" \
                "would each get a private C++ exception tag (see patches/0004)" >&2
            return 1
        fi
    elif [ "$expectation" = defined ]; then
        echo "ERROR: $archive does not define __cpp_exception;" \
            "C++ main programs would have no exception tag" >&2
        return 1
    fi
}

# LIBCXXABI_HAS_CXA_THREAD_ATEXIT_IMPL=OFF: with
# CMAKE_TRY_COMPILE_TARGET_TYPE=STATIC_LIBRARY, CMake's check_library_exists
# only compiles, never links, so it reports every function present. musl has
# no __cxa_thread_atexit_impl, so libc++abi must use its own pthread-key
# implementation of __cxa_thread_atexit (the answer is seeded, not probed).
build_libcxx_variant() {
    local variant_build_dir="$1"; shift
    local variant_asm_flags="$1"
    local variant_c_flags="$1 $CALLTYPES_FLAGS"; shift
    rm -rf "$variant_build_dir"
    mkdir -p "$variant_build_dir"
    ( cd "$variant_build_dir"
      cmake -G "Unix Makefiles" -S "$LLVM_SRC_DIR/runtimes" \
        -DLLVM_ENABLE_RUNTIMES="libcxx;libcxxabi;libunwind" \
        -DCMAKE_SYSTEM_NAME=Kandelo \
        -DCMAKE_MODULE_PATH="$REPO_ROOT/sdk/cmake" \
        -DCMAKE_SYSTEM_PROCESSOR="${ARCH}" \
        -DCMAKE_C_COMPILER="$LLVM_CLANG" \
        -DCMAKE_CXX_COMPILER="$LLVM_CLANG" \
        -DCMAKE_ASM_COMPILER="$LLVM_CLANG" \
        -DCMAKE_AR="$LLVM_AR" \
        -DCMAKE_RANLIB="$LLVM_RANLIB" \
        -DCMAKE_NM="$LLVM_NM" \
        -DCMAKE_C_COMPILER_TARGET="${WASM_TARGET}" \
        -DCMAKE_CXX_COMPILER_TARGET="${WASM_TARGET}" \
        -DCMAKE_ASM_COMPILER_TARGET="${WASM_TARGET}" \
        -DCMAKE_C_FLAGS="${variant_c_flags}" \
        -DCMAKE_CXX_FLAGS="${variant_c_flags}" \
        -DCMAKE_ASM_FLAGS="${variant_asm_flags}" \
        -DCMAKE_SYSROOT="${SYSROOT}" \
        -DCMAKE_TRY_COMPILE_TARGET_TYPE=STATIC_LIBRARY \
        \
        -DLIBCXX_ENABLE_SHARED=OFF \
        -DLIBCXX_ENABLE_STATIC=ON \
        -DLIBCXX_ENABLE_EXCEPTIONS=ON \
        -DLIBCXX_ENABLE_RTTI=ON \
        -DLIBCXX_HAS_MUSL_LIBC=ON \
        -DLIBCXX_HAS_PTHREAD_API=ON \
        -DLIBCXX_CXX_ABI=libcxxabi \
        -DLIBCXX_INCLUDE_BENCHMARKS=OFF \
        -DLIBCXX_INCLUDE_TESTS=OFF \
        -DLIBCXX_ENABLE_FILESYSTEM=ON \
        -DLIBCXX_ENABLE_MONOTONIC_CLOCK=ON \
        -DLIBCXX_ENABLE_RANDOM_DEVICE=ON \
        -DLIBCXX_ENABLE_LOCALIZATION=ON \
        -DLIBCXX_ENABLE_WIDE_CHARACTERS=ON \
        -DLIBCXX_ENABLE_NEW_DELETE_DEFINITIONS=ON \
        \
        -DLIBCXXABI_ENABLE_SHARED=OFF \
        -DLIBCXXABI_ENABLE_STATIC=ON \
        -DLIBCXXABI_ENABLE_EXCEPTIONS=ON \
        -DLIBCXXABI_USE_LLVM_UNWINDER=ON \
        -DLIBCXXABI_ENABLE_STATIC_UNWINDER=ON \
        -DLIBCXXABI_STATICALLY_LINK_UNWINDER_IN_STATIC_LIBRARY=ON \
        -DLIBCXXABI_ENABLE_THREADS=ON \
        -DLIBCXXABI_HAS_CXA_THREAD_ATEXIT_IMPL=OFF \
        -DLIBCXXABI_HAS_PTHREAD_API=ON \
        -DLIBCXXABI_INCLUDE_TESTS=OFF \
        \
        -DLIBUNWIND_ENABLE_SHARED=OFF \
        -DLIBUNWIND_ENABLE_STATIC=ON \
        -DLIBUNWIND_ENABLE_THREADS=ON \
        -DLIBUNWIND_ENABLE_ASSERTIONS=OFF \
        -DLIBUNWIND_USE_COMPILER_RT=OFF \
        -DLIBUNWIND_INCLUDE_TESTS=OFF \
        -DLIBUNWIND_HIDE_SYMBOLS=ON \
        \
        -DCMAKE_SIZEOF_VOID_P="${SIZEOF_VOID_P}" \
        "$@" \
        2>&1 | tail -20

      echo "==> Compiling (this may take a few minutes)..."
      if ! make -j"$NPROC" cxx cxxabi unwind > "$variant_build_dir/build.log" 2>&1; then
          echo "ERROR: libc++ compile failed; first diagnostics:" >&2
          grep -n -m20 -E 'error:|fatal error:|Error [0-9]|FAILED:' "$variant_build_dir/build.log" >&2 || true
          tail -40 "$variant_build_dir/build.log" >&2
          exit 1
      fi
      tail -10 "$variant_build_dir/build.log" )
}

echo "==> Building default (static, non-PIC) libc++/libc++abi for ${ARCH}..."
build_libcxx_variant "$BUILD_DIR" "${WASM_C_FLAGS}"

# --- Install into the resolver's OUT_DIR ---
echo "==> Installing to $INSTALL_DIR..."
mkdir -p "$INSTALL_DIR/lib" "$INSTALL_DIR/include/c++/v1"

# Find and install built archives.
LIBCXX_A=$(find "$BUILD_DIR" -name "libc++.a" -not -path "*/CMakeFiles/*" | head -1)
LIBCXXABI_A=$(find "$BUILD_DIR" -name "libc++abi.a" -not -path "*/CMakeFiles/*" | head -1)

if [ -z "$LIBCXX_A" ] || [ -z "$LIBCXXABI_A" ]; then
    echo "ERROR: Built libraries not found under $BUILD_DIR" >&2
    exit 1
fi

cp "$LIBCXX_A" "$INSTALL_DIR/lib/libc++.a"
cp "$LIBCXXABI_A" "$INSTALL_DIR/lib/libc++abi.a"

# Install libc++ headers from the build tree, NOT from the host LLVM.
# The CMake runtimes build stages a complete, version-matched header set under
# $BUILD_DIR/include/c++/v1: the bulk headers from the Nix-provided libcxx
# source, plus the build-generated __config_site, __assertion_handler,
# module.modulemap, and the libc++abi headers (cxxabi.h, __cxxabi_config.h).
# Sourcing from here makes the artifact hermetic: headers, lib/, and
# __config_site all come from the source version compiled into the libraries.
#
# The previous approach copied headers from the host $LLVM_PREFIX while
# generating __config_site from the package source. When the host LLVM drifted
# ahead of the package version (e.g. a newer host LLVM leaking into a non-pure
# shell), a newer host header
# (__configuration/hardening.h, added in LLVM 22) demanded config macros
# (_LIBCPP_ASSERTION_SEMANTIC_DEFAULT) that the older __config_site never emits,
# breaking every downstream C++ build with a
# cryptic "_LIBCPP_ASSERTION_SEMANTIC_DEFAULT is not defined" error.
STAGED_HEADERS="$BUILD_DIR/include/c++/v1"
if [ ! -f "$STAGED_HEADERS/__config_site" ] || [ ! -f "$STAGED_HEADERS/vector" ]; then
    echo "ERROR: staged header tree incomplete at $STAGED_HEADERS" >&2
    echo "       (expected __config_site + vector from the cxx-headers build target)" >&2
    exit 1
fi
# cp -RL dereferences any symlinks CMake staged into the source tree, so
# the installed copy stays self-contained after $BUILD_DIR is removed.
cp -RL "$STAGED_HEADERS/." "$INSTALL_DIR/include/c++/v1/"
chmod -R u+w "$INSTALL_DIR/include/c++/v1/"
# The .in template is a build input, not a consumer header.
rm -f "$INSTALL_DIR/include/c++/v1/__config_site.in"

# Guard against header/__config_site version mixing: compile a
# representative consumer translation unit against the freshly installed
# header set with the same wasm target. <vector>/<string>/<stdexcept>
# pull in __config, __config_site, the hardening config, the assertion
# handler, and the libc++abi headers, so any inconsistency (a header
# demanding a config macro the __config_site does not define, a missing
# generated header) fails HERE, loudly, at package-build time instead of
# surfacing later in a downstream C++ build. Do not remove: this is the
# check that makes shipping a mixed-version header set impossible.
echo "==> Verifying installed libc++ headers are self-consistent..."
SMOKE_SRC="$BUILD_DIR/.libcxx-smoke.cpp"
SMOKE_LOG="$BUILD_DIR/.libcxx-smoke.log"
cat > "$SMOKE_SRC" <<'EOF'
#include <vector>
#include <string>
#include <stdexcept>
int main() {
    std::vector<int> v;
    v.push_back(1);
    std::string s = "ok";
    if (v.empty()) throw std::runtime_error(s);
    return static_cast<int>(v.size() + s.size());
}
EOF
# shellcheck disable=SC2086 # WASM_C_FLAGS is an intentional word list.
if ! "$LLVM_CLANG" ${WASM_C_FLAGS} \
        -nostdinc++ -isystem "$INSTALL_DIR/include/c++/v1" \
        -c "$SMOKE_SRC" -o "$BUILD_DIR/.libcxx-smoke.o" 2>"$SMOKE_LOG"; then
    echo "ERROR: installed libc++ headers failed a smoke compile." >&2
    echo "       Headers and __config_site are inconsistent (version mix?)." >&2
    sed 's/^/    /' "$SMOKE_LOG" >&2
    exit 1
fi
echo "==> Header smoke compile passed."

# --- Position-independent variant for wasm side modules ---
# The default archives above are non-PIC, which is correct for the common case:
# static linking into a main wasm module (php.wasm, mariadb, ruby). But a wasm
# SIDE MODULE (built with `-shared --experimental-pic`, e.g. PHP's intl.so, which
# statically absorbs libc++/libc++abi) requires EVERY input object to be
# position-independent, or wasm-ld fails with "relocation R_WASM_MEMORY_ADDR_SLEB
# cannot be used against symbol ...; recompile with -fPIC". Emit a parallel PIC
# pair alongside the defaults. This is purely additive: libc++.a / libc++abi.a
# and the header set above are untouched, so existing static consumers are
# unaffected; only side-module consumers reach for the -pic archives.
echo "==> Building position-independent libc++/libc++abi (for wasm side modules)..."
PIC_BUILD_DIR="$WORK_DIR/build-${ARCH}-pic"
build_libcxx_variant "$PIC_BUILD_DIR" "${WASM_C_FLAGS} -fPIC" -DCMAKE_POSITION_INDEPENDENT_CODE=ON

LIBCXX_PIC_A=$(find "$PIC_BUILD_DIR" -name "libc++.a" -not -path "*/CMakeFiles/*" | head -1)
LIBCXXABI_PIC_A=$(find "$PIC_BUILD_DIR" -name "libc++abi.a" -not -path "*/CMakeFiles/*" | head -1)
if [ -z "$LIBCXX_PIC_A" ] || [ -z "$LIBCXXABI_PIC_A" ]; then
    echo "ERROR: PIC libraries not found under $PIC_BUILD_DIR" >&2
    exit 1
fi
cp "$LIBCXX_PIC_A" "$INSTALL_DIR/lib/libc++-pic.a"
cp "$LIBCXXABI_PIC_A" "$INSTALL_DIR/lib/libc++abi-pic.a"

# The one part of the runtime every C++ library needs its own copy of, when it
# takes the rest from the program (-fkandelo-shared-libraries): compiled
# landing pads address the unwinder's per-thread context as a thread-local of
# their own module.
echo "==> Extracting the per-module unwinder object..."
UNWIND_MODULE_DIR="$WORK_DIR/unwind-module"
mkdir "$UNWIND_MODULE_DIR"
(cd "$UNWIND_MODULE_DIR" && "$LLVM_AR" x "$LIBCXXABI_PIC_A" Unwind-wasm.c.o)
"$LLVM_AR" rcs "$INSTALL_DIR/lib/libunwind-module.a" "$UNWIND_MODULE_DIR/Unwind-wasm.c.o"

echo "==> Verifying every libc++ archive member targets ${ARCH}..."
for archive in libc++.a libc++abi.a libc++-pic.a libc++abi-pic.a libunwind-module.a; do
    check_libcxx_archive "$INSTALL_DIR/lib/$archive" "$ARCH" "$WORK_DIR/$archive.headers.log"
done
echo "==> Verifying libc++abi defines __cxa_thread_atexit..."
for archive in libc++abi.a libc++abi-pic.a; do
    check_libcxxabi_thread_atexit "$INSTALL_DIR/lib/$archive" "$WORK_DIR/$archive.symbols.log"
done
echo "==> Verifying __cpp_exception linkage (defined non-PIC, imported PIC)..."
check_cpp_exception_tag "$INSTALL_DIR/lib/libc++abi.a" defined \
    "$WORK_DIR/libc++abi.a.tag-symbols.log"
for archive in libc++-pic.a libc++abi-pic.a; do
    check_cpp_exception_tag "$INSTALL_DIR/lib/$archive" imported \
        "$WORK_DIR/$archive.tag-symbols.log"
done

echo "==> Done!"
echo "  libc++.a:        $(wc -c < "$INSTALL_DIR/lib/libc++.a" | tr -d ' ') bytes"
echo "  libc++abi.a:     $(wc -c < "$INSTALL_DIR/lib/libc++abi.a" | tr -d ' ') bytes"
echo "  libc++-pic.a:    $(wc -c < "$INSTALL_DIR/lib/libc++-pic.a" | tr -d ' ') bytes"
echo "  libc++abi-pic.a: $(wc -c < "$INSTALL_DIR/lib/libc++abi-pic.a" | tr -d ' ') bytes"
echo "  headers:         $INSTALL_DIR/include/c++/v1/"
