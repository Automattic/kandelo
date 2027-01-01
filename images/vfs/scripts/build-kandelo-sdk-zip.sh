#!/usr/bin/env bash
#
# Build kandelo-sdk.zip for the browser shell demo.
#
# Packages the whole C/C++ toolchain — clang/wasm-ld/llvm-ar/llvm-ranlib/
# llvm-nm, the Clang resource headers, the wasm32 sysroot (libc + libc++),
# the SDK driver (wasm32posix-cc and the other SDK tools) and wasm-opt — into
# a single archive. The demo registers this as a lazy archive with mount
# prefix /usr/, so entries become /usr/lib/llvm/bin/clang,
# /usr/include/stdio.h, /usr/lib/libc.a, /usr/bin/cc, and so on. On first exec of cc
# (or clang), the whole archive is fetched and unpacked in one go.
#
# The SDK driver is the build machine's driver (crates/kandelo-cc) compiled
# for Kandelo and wasm-opt is the Binaryen release the build machine uses, so
# a program compiled inside Kandelo goes through the same compiler, linker and
# post-link jobs it would on the build machine. The guest driver prepares
# plugins and their hosts at link time. The standalone fork tool has its
# own package (see docs/sdk-guide.md).
#
# Usage:
#   build-kandelo-sdk-zip.sh <clang-dir> <libcxx-dir> <kandelo-cc-dir> \
#       <binaryen-dir> <continuation-dir> <profile-runtime-dir> <output.zip> \
#       [<libdrm-prefix>]
#
# <clang-dir> is the resolved `clang` package output directory (the 5 wasm
# binaries: clang.wasm, wasm-ld.wasm, llvm-ar.wasm, llvm-ranlib.wasm,
# llvm-nm.wasm). <libcxx-dir> is the resolved `libcxx` package output
# directory (lib/libc++.a, lib/libc++abi.a, lib/libunwind-module.a,
# include/c++/v1). <kandelo-cc-dir>
# holds kandelo-cc.wasm and kandelo-rustc-wrapper.wasm, and <binaryen-dir> wasm-opt.wasm. <continuation-dir>
# is the resolved `kandelo-continuation` package and <profile-runtime-dir>
# the resolved `clang-profile-runtime` package. This script does
# not resolve packages itself — canonical package builds pass their direct
# dependencies explicitly. stage-sdk-sysroot.sh copies the declared files
# from $WASM_POSIX_SYSROOT (default: this checkout's sysroot/). The optional
# libdrm prefix supplies the graphics inputs for a core-only sysroot.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"

if [ "$#" -lt 7 ] || [ "$#" -gt 8 ] || { [ "$#" -eq 8 ] && [ -z "$8" ]; }; then
    echo "usage: $0 <clang-dir> <libcxx-dir> <kandelo-cc-dir> <binaryen-dir> <continuation-dir> <profile-runtime-dir> <output.zip> [<libdrm-prefix>]" >&2
    exit 2
fi

CLANG_DIR="$1"
LIBCXX_DIR="$2"
KANDELO_CC_DIR="$3"
BINARYEN_DIR="$4"
CONTINUATION_DIR="$5"
PROFILE_RUNTIME_DIR="$6"
OUTPUT_FILE="$7"
LIBDRM_PREFIX="${8:-}"
# The build machine's wasm32 sysroot, chosen as the SDK driver chooses it.
SYSROOT_DIR="${WASM_POSIX_SYSROOT:-$REPO_ROOT/sysroot}"

require_file() {
    local label="$1"
    local path="$2"
    if [ ! -f "$path" ]; then
        echo "build-kandelo-sdk-zip: required $label missing: $path" >&2
        exit 1
    fi
}

require_dir() {
    local label="$1"
    local path="$2"
    if [ ! -d "$path" ]; then
        echo "build-kandelo-sdk-zip: required $label missing: $path" >&2
        exit 1
    fi
}

require_file "clang.wasm" "$CLANG_DIR/clang.wasm"
require_file "wasm-ld.wasm" "$CLANG_DIR/wasm-ld.wasm"
require_file "llvm-ar.wasm" "$CLANG_DIR/llvm-ar.wasm"
require_file "llvm-ranlib.wasm" "$CLANG_DIR/llvm-ranlib.wasm"
require_file "llvm-nm.wasm" "$CLANG_DIR/llvm-nm.wasm"
require_file "libc++.a" "$LIBCXX_DIR/lib/libc++.a"
require_file "libc++abi.a" "$LIBCXX_DIR/lib/libc++abi.a"
require_file "libunwind-module.a" "$LIBCXX_DIR/lib/libunwind-module.a"
require_dir "libc++ headers" "$LIBCXX_DIR/include/c++/v1"
require_file "kandelo-cc.wasm" "$KANDELO_CC_DIR/kandelo-cc.wasm"
require_file "kandelo-rustc-wrapper.wasm" "$KANDELO_CC_DIR/kandelo-rustc-wrapper.wasm"
require_file "wasm-opt.wasm" "$BINARYEN_DIR/wasm-opt.wasm"
require_file "libkandelo-continuation.a" "$CONTINUATION_DIR/lib/libkandelo-continuation.a"
require_file "kandelo-continuation.h" "$CONTINUATION_DIR/include/kandelo-continuation.h"
require_file "libclang_rt.profile.a" "$PROFILE_RUNTIME_DIR/lib/libclang_rt.profile.a"
require_file "config.site" "$REPO_ROOT/sdk/config.site"

if [ -n "${CLANG_RESOURCE_DIR:-}" ]; then
    HOST_CLANG_RESOURCE_DIR="$CLANG_RESOURCE_DIR"
else
    command -v clang >/dev/null || {
        echo "build-kandelo-sdk-zip: host clang not found (need it for --print-resource-dir); run via scripts/dev-shell.sh or set CLANG_RESOURCE_DIR" >&2
        exit 1
    }
    HOST_CLANG_RESOURCE_DIR="$(clang --print-resource-dir)"
fi
if [ -z "$HOST_CLANG_RESOURCE_DIR" ]; then
    echo "build-kandelo-sdk-zip: clang --print-resource-dir returned an empty path" >&2
    exit 1
fi
require_dir "Clang resource headers" "$HOST_CLANG_RESOURCE_DIR/include"
# The resource headers are part of the compiler: they must be the guest
# clang's own version, or a program could compile differently inside
# Kandelo. They come from the build machine's clang, so require the same
# release the clang package builds.
CLANG_VERSION="$(sed -n 's/^version = "\(.*\)"$/\1/p' "$REPO_ROOT/packages/registry/clang/package.toml")"
if [ -z "$CLANG_VERSION" ]; then
    echo "build-kandelo-sdk-zip: no version in packages/registry/clang/package.toml" >&2
    exit 1
fi
HOST_CLANG_VERSION="$(clang --version 2>/dev/null | sed -n 's/.*clang version \([0-9.]*\).*/\1/p' | head -1)"
if [ -z "${CLANG_RESOURCE_DIR:-}" ] && [ "$HOST_CLANG_VERSION" != "$CLANG_VERSION" ]; then
    echo "build-kandelo-sdk-zip: the build machine's clang is $HOST_CLANG_VERSION, the guest clang $CLANG_VERSION; their resource headers differ" >&2
    exit 1
fi

OUTPUT_DIR="$(dirname "$OUTPUT_FILE")"
mkdir -p "$OUTPUT_DIR"
rm -f "$OUTPUT_FILE"

if [ -n "${WASM_POSIX_DEP_WORK_DIR:-}" ]; then
    STAGING="$(mktemp -d "$WASM_POSIX_DEP_WORK_DIR/kandelo-sdk-zip.XXXXXX")"
else
    STAGING="$(mktemp -d)"
fi
# `cp -RL` below copies the host Clang resource-header tree, which may live
# in a read-only store (e.g. Nix) with non-writable directory modes. BSD cp
# (macOS) preserves those modes on `-R` even without `-p`, unlike GNU cp, so
# without restoring write permission first, cleanup on exit fails partway
# through and leaves the private staging tree behind.
trap 'chmod -R u+w "$STAGING" 2>/dev/null; rm -rf "$STAGING"' EXIT

echo "==> Staging kandelo-sdk.zip..."
echo "    clang dir:  $CLANG_DIR"
echo "    libcxx dir: $LIBCXX_DIR"
echo "    resources:  $HOST_CLANG_RESOURCE_DIR"

# --- include, lib — the wasm32 sysroot: musl, graphics libraries, libc++ ---
# The archive is mounted at /usr, so the sysroot is the guest's own /usr:
# its headers are /usr/include and its libraries /usr/lib, where a Unix
# system keeps them (docs/filesystem-layout.md). Only the SDK's declared
# sysroot content: the shared build-machine sysroot also holds whatever
# other tools staged there (scripts/build-programs.sh copies GTK, glib,
# SDL2 and other fixture libraries into it), and those are not inputs of
# this archive. The freshness stamps (.kandelo-*) stay behind too: they
# hash this checkout's inputs, so they differ between checkouts whose
# libraries are byte-identical. It is staged first, because
# stage-sdk-sysroot.sh checks an empty destination.
sysroot_stage_args=("$SYSROOT_DIR" "$STAGING")
if [ -n "$LIBDRM_PREFIX" ]; then
    sysroot_stage_args+=("$LIBDRM_PREFIX")
fi
bash "$SCRIPT_DIR/stage-sdk-sysroot.sh" "${sysroot_stage_args[@]}"
cp "$LIBCXX_DIR/lib/libc++.a" "$STAGING/lib/libc++.a"
cp "$LIBCXX_DIR/lib/libc++abi.a" "$STAGING/lib/libc++abi.a"
# A C++ shared library links the unwinder's per-module context from it.
cp "$LIBCXX_DIR/lib/libunwind-module.a" "$STAGING/lib/libunwind-module.a"
cp "$CONTINUATION_DIR/lib/libkandelo-continuation.a" "$STAGING/lib/"
cp "$CONTINUATION_DIR/include/kandelo-continuation.h" "$STAGING/include/"
cp "$PROFILE_RUNTIME_DIR/lib/libclang_rt.profile.a" "$STAGING/lib/"
mkdir -p "$STAGING/include/c++"
cp -RL "$LIBCXX_DIR/include/c++/v1" "$STAGING/include/c++/v1"

# --- lib/llvm/bin — the toolchain binaries, stored without .wasm ---
mkdir -p "$STAGING/lib/llvm/bin"
cp -L "$CLANG_DIR/clang.wasm" "$STAGING/lib/llvm/bin/clang"
cp -L "$CLANG_DIR/wasm-ld.wasm" "$STAGING/lib/llvm/bin/wasm-ld"
cp -L "$CLANG_DIR/llvm-ar.wasm" "$STAGING/lib/llvm/bin/llvm-ar"
cp -L "$CLANG_DIR/llvm-ranlib.wasm" "$STAGING/lib/llvm/bin/llvm-ranlib"
cp -L "$CLANG_DIR/llvm-nm.wasm" "$STAGING/lib/llvm/bin/llvm-nm"
chmod 755 \
    "$STAGING/lib/llvm/bin/clang" \
    "$STAGING/lib/llvm/bin/wasm-ld" \
    "$STAGING/lib/llvm/bin/llvm-ar" \
    "$STAGING/lib/llvm/bin/llvm-ranlib" \
    "$STAGING/lib/llvm/bin/llvm-nm"
ln -s clang "$STAGING/lib/llvm/bin/clang++"

# --- lib/llvm/lib/clang/<major> — Clang resource headers ---
# The guest clang looks for its resource directory at ../lib/clang/<major>
# relative to its binary, so the directory follows the clang package major.
CLANG_MAJOR="${CLANG_VERSION%%.*}"
mkdir -p "$STAGING/lib/llvm/lib/clang/$CLANG_MAJOR"
# Only target-independent headers belong in the guest resource tree. Host
# compiler-rt libraries (e.g. Darwin Mach-O archives) are not guest libraries.
cp -RL "$HOST_CLANG_RESOURCE_DIR/include" "$STAGING/lib/llvm/lib/clang/$CLANG_MAJOR/"

# --- lib/kandelo/wasm32posix/glue — the glue sources AND their headers. The SDK driver
# compiles the glue into every executable it links (the same way it does on
# the build machine), and channel_syscall.c #includes abi_constants.h (plus
# syscall_imports.h), so the headers ship alongside the .c files.
mkdir -p "$STAGING/lib/kandelo/wasm32posix/glue"
cp -RL "$REPO_ROOT/libc/glue/." "$STAGING/lib/kandelo/wasm32posix/glue/"

# --- bin — the SDK driver under every SDK tool name, and wasm-opt. One
# driver program; the name it runs as selects the tool.
mkdir -p "$STAGING/bin"
cp -L "$KANDELO_CC_DIR/kandelo-cc.wasm" "$STAGING/bin/kandelo-cc"
cp -L "$KANDELO_CC_DIR/kandelo-rustc-wrapper.wasm" "$STAGING/bin/kandelo-rustc-wrapper"
cp -L "$BINARYEN_DIR/wasm-opt.wasm" "$STAGING/bin/wasm-opt"
chmod 755 "$STAGING/bin/kandelo-cc" "$STAGING/bin/kandelo-rustc-wrapper" "$STAGING/bin/wasm-opt"
for tool in cc c++ ar ranlib nm strip configure pkg-config; do
    ln -s kandelo-cc "$STAGING/bin/wasm32posix-$tool"
done
for name in cc c89 c99 c++ clang clang++ cpp kandelo-go-tool; do
    ln -s kandelo-cc "$STAGING/bin/$name"
done
# ld is WebAssembly's linker, wasm-ld. Native configure scripts look for an
# ld on PATH (libtool's LT_PATH_LD, gnulib's lib-ld.m4 behind gettext and
# AC_LIB_LINKFLAGS) and stop without one. They use it only for relocatable
# links (`ld -r`) and to classify the linker. Programs still link through
# cc, which adds the glue, ABI stamp and instrumentation a raw `ld` link
# lacks (docs/sdk-guide.md, "GNU build tools"). The script itself says why
# it is a script and not a symlink.
cat > "$STAGING/bin/ld" <<'LD'
#!/bin/sh
# ld for configure scripts: WebAssembly's linker is wasm-ld. Link programs
# with cc, which adds the Kandelo glue a direct ld link lacks.
#
# This is a script, not a symlink, because lld chooses which linker to be
# from the name it runs as: "wasm-ld" selects the WebAssembly linker, while
# "ld" selects the ELF one. Kandelo's lld is built with only the WebAssembly
# linker (packages/registry/clang/patches/0003-wasm-only-lld-driver.patch),
# so run as "ld" it has no linker to run and exits 1 without a message.
# exec keeps the name wasm-ld.
exec /usr/lib/llvm/bin/wasm-ld "$@"
LD
chmod 755 "$STAGING/bin/ld"

# --- lib/kandelo/wasm32posix/config.site — autoconf cross-compilation cache ---
cp "$REPO_ROOT/sdk/config.site" "$STAGING/lib/kandelo/wasm32posix/config.site"

bash "$SCRIPT_DIR/create-deterministic-zip.sh" "$STAGING" "$OUTPUT_FILE"

echo "    $(find "$STAGING" -type f | wc -l | tr -d ' ') files"
ls -lh "$OUTPUT_FILE"
