#!/usr/bin/env bash
# Cross-build the Swift compiler (swift-frontend) and its standard library to
# run inside Kandelo. Run from the repository dev shell. The script prints its
# output, <work-dir>/install/usr, a /usr tree with bin/swift-frontend and the
# standard library.
#
# usage: sdk/swift/build-guest.sh <checkout> <host-build> <libcxx-package-dir> \
#            <libuuid-package-dir> <work-dir>
#
# <checkout> holds the patched swift, llvm-project and cmark sources
# (apply-patches.sh). <host-build> is build-host.sh's output directory
# (llvm-host, swift-host) built from the same sources; its TableGen, swiftc
# and Swift's build tools run on the build machine while the guest compiler
# builds. The C SDK seed is $WASM_POSIX_SYSROOT, or the checkout's sysroot.
set -euo pipefail

if [ "$#" -ne 5 ]; then
    sed -n '5,6p' "$0" >&2
    exit 2
fi

checkout=$(cd "$1" && pwd)
host_build=$(cd "$2" && pwd)
libcxx=$(cd "$3" && pwd)
libuuid=$(cd "$4" && pwd)
mkdir -p "$5"
work=$(cd "$5" && pwd -P)
repo=$(cd "$(dirname "$0")/../.." && pwd)
jobs=${KANDELO_SWIFT_BUILD_JOBS:-8}

cd "$repo"
source sdk/activate.sh
source scripts/package-build-roots.sh
host_llvm=$(find "$host_build" -maxdepth 1 -type d -name 'llvm-*' | head -n 1)
host_swift=$(find "$host_build" -maxdepth 1 -type d -name 'swift-*' | head -n 1)
for path in "$host_llvm/bin/llvm-tblgen" "$host_llvm/bin/clang-tblgen" \
    "$host_swift/bin/swift-def-to-strings-converter" "$libcxx/lib/libc++.a" \
    "$libuuid/lib/libuuid.a"; do
    [ -e "$path" ] || { echo "build-guest.sh: missing $path" >&2; exit 1; }
done

# The C driver otherwise finds its link glue by walking up from the current
# directory, which inside another checkout's scratch tree finds that checkout.
export WASM_POSIX_GLUE_DIR="$repo/libc/glue"
export WASM_POSIX_DEP_WORK_DIR="$work" WASM_POSIX_DEP_LIBCXX_DIR="$libcxx"
# The sysroot with libc++ overlaid. Its path is part of every compile
# command, so it is made once and reused; remove it to pick up a new sysroot.
sysroot_seed=${WASM_POSIX_SYSROOT:-$repo/sysroot}
export WASM_POSIX_SYSROOT="$work/sysroot"
if [ ! -d "$WASM_POSIX_SYSROOT" ]; then
    mv "$(kandelo_package_prepare_private_sysroot guest-swift "$sysroot_seed" libcxx)" \
        "$WASM_POSIX_SYSROOT"
fi

# musl omits the BSD <machine/endian.h> that LLVM's ADT/bit.h includes on
# Unix; map it to <endian.h> for this build only, as the clang package does.
compat="$work/compat-include"
mkdir -p "$compat/machine"
printf '#ifndef _MACHINE_ENDIAN_H\n#define _MACHINE_ENDIAN_H\n#include <endian.h>\n#endif\n' \
    > "$compat/machine/endian.h"

common_flags="-g0 -fno-exceptions -fno-rtti -isystem $compat -DCLANG_BUILD_STATIC -DLLVM_BUILD_STATIC"
# -lkandelo-mprotect: libc.a has no mprotect(). LLVMSupport's mapped-memory
# code calls it for executable requests only, which the opt-in library
# refuses with ENOTSUP; the compiler does not JIT. The clang package links it
# for the same reason (docs/sdk-guide.md, opt-in libraries).
# --no-kandelo-fork-for-plugins: LLVM's CMake links with -ldl, which asks the
# SDK to keep fork for plugins that fork. This compiler loads no plugin
# (macros are not built) and starts its tools with posix_spawn, so it links
# without fork and the instrumenter makes no function resumable.
link_flags="-Wl,--threads=1 $libcxx/lib/libc++.a $libcxx/lib/libc++abi.a -lkandelo-mprotect"
link_flags+=" -Wl,--no-kandelo-fork-for-plugins"
cross=(
    -G Ninja
    -DCMAKE_BUILD_TYPE=MinSizeRel
    -DCMAKE_SYSTEM_NAME=Kandelo -DCMAKE_SYSTEM_PROCESSOR=wasm32
    "-DCMAKE_MODULE_PATH=$repo/sdk/cmake"
    "-DCMAKE_C_COMPILER=$(command -v wasm32posix-cc)"
    "-DCMAKE_CXX_COMPILER=$(command -v wasm32posix-c++)"
    "-DCMAKE_AR=$(command -v wasm32posix-ar)"
    "-DCMAKE_RANLIB=$(command -v wasm32posix-ranlib)"
    "-DCMAKE_NM=$(command -v wasm32posix-nm)"
    -DCMAKE_TRY_COMPILE_TARGET_TYPE=STATIC_LIBRARY
    "-DCMAKE_C_FLAGS=$common_flags"
    "-DCMAKE_CXX_FLAGS=$common_flags"
    "-DCMAKE_EXE_LINKER_FLAGS=$link_flags"
    -DCMAKE_FIND_ROOT_PATH_MODE_PROGRAM=NEVER
    -DCMAKE_FIND_ROOT_PATH_MODE_LIBRARY=ONLY
    -DCMAKE_FIND_ROOT_PATH_MODE_INCLUDE=ONLY
    -DCMAKE_FIND_ROOT_PATH_MODE_PACKAGE=ONLY
    -DCMAKE_DISABLE_PRECOMPILE_HEADERS=ON
)

# --- LLVM and Clang libraries ---------------------------------------------
# Configure checks compile static libraries without linking, so a function
# that libc declares but nothing defines reads as present. Wasm has no DWARF
# frame registration for LLVM's JIT to call.
llvm_build="$work/llvm"
cmake -S "$checkout/llvm-project/llvm" -B "$llvm_build" "${cross[@]}" \
    -DHAVE_REGISTER_FRAME=0 -DHAVE_DEREGISTER_FRAME=0 \
    "-DLLVM_TABLEGEN=$host_llvm/bin/llvm-tblgen" \
    "-DCLANG_TABLEGEN=$host_llvm/bin/clang-tblgen" \
    -DLLVM_ENABLE_PROJECTS=clang -DLLVM_TARGETS_TO_BUILD=WebAssembly \
    -DLLVM_DEFAULT_TARGET_TRIPLE=wasm32-unknown-kandelo-musl \
    -DLLVM_HOST_TRIPLE=wasm32-unknown-unknown \
    -DLLVM_BUILD_TOOLS=OFF -DLLVM_INCLUDE_TOOLS=ON -DLLVM_INCLUDE_UTILS=OFF \
    -DCLANG_BUILD_TOOLS=OFF -DLLVM_INCLUDE_TESTS=OFF -DCLANG_INCLUDE_TESTS=OFF \
    -DLLVM_INCLUDE_BENCHMARKS=OFF -DLLVM_INCLUDE_EXAMPLES=OFF \
    -DLLVM_INCLUDE_DOCS=OFF -DCLANG_INCLUDE_DOCS=OFF \
    -DLLVM_ENABLE_ASSERTIONS=OFF -DLLVM_ENABLE_BACKTRACES=OFF \
    -DLLVM_ENABLE_EH=OFF -DLLVM_ENABLE_RTTI=OFF -DLLVM_ENABLE_THREADS=OFF \
    -DLLVM_ENABLE_PIC=OFF -DLLVM_ENABLE_ZLIB=OFF -DLLVM_ENABLE_ZSTD=OFF \
    -DLLVM_ENABLE_LIBXML2=OFF -DLLVM_ENABLE_LIBEDIT=OFF -DLLVM_ENABLE_TERMINFO=OFF \
    -DLLVM_ENABLE_LIBCXX=ON -DLLVM_BUILD_LLVM_DYLIB=OFF -DLLVM_LINK_LLVM_DYLIB=OFF \
    -DBUILD_SHARED_LIBS=OFF -DCLANG_ENABLE_OBJC_REWRITER=OFF \
    -DCLANG_ENABLE_STATIC_ANALYZER=OFF -DCLANG_PLUGIN_SUPPORT=OFF
# Build only the static libraries. The default target also builds Clang's
# tools and Apple's IndexStore shared library, which the compiler does not use.
llvm_libraries=$(ninja -C "$llvm_build" -t targets all |
    sed -n 's|^\(lib/lib[A-Za-z0-9_]*\.a\): .*|\1|p' | sort -u)
# shellcheck disable=SC2086 # one target per word
ninja -C "$llvm_build" -j "$jobs" $llvm_libraries

# --- cmark, Swift's Markdown parser for documentation comments ------------
cmark_build="$work/cmark"
cmake -S "$checkout/cmark" -B "$cmark_build" "${cross[@]}" \
    -DBUILD_TESTING=OFF -DCMARK_THREADING=OFF
cmake --build "$cmark_build" --target libcmark-gfm --parallel "$jobs"

# --- The Swift compiler and its standard library ------------------------
# CMake's Kandelo system name selects the KANDELO SDK as the compiler's host
# (swift-6.4.2-kandelo-sdk.patch). Part of the compiler, the SIL optimizer
# among it, is written in Swift and uses C++ interop. Those modules are
# compiled for Kandelo by the build machine's swiftc against the standard
# library built in the same tree (Swift's CROSSCOMPILE bootstrapping mode),
# so the standard library is built here with the compiler, with the same
# settings as build-stdlib.sh. swift-syntax, and with it macros and the
# Swift-written parser, is not built, nor is libSwiftScan, the dependency
# scanner library for the separate swift-driver.
target_args=$(paste -sd ';' "$repo/sdk/swift/swiftc-target.args")
# The Swift modules import the compiler's C++ headers, so their Clang importer
# sees the same configuration as the C++ compiles above.
importer_args="-Xcc;-isystem;-Xcc;$compat;-Xcc;-DCLANG_BUILD_STATIC;-Xcc;-DLLVM_BUILD_STATIC"
swift_build="$work/swift"
cmake -S "$checkout/swift" -B "$swift_build" "${cross[@]}" \
    "-DLLVM_DIR=$llvm_build/lib/cmake/llvm" \
    "-DClang_DIR=$llvm_build/lib/cmake/clang" \
    "-DLLVM_TABLEGEN=$host_llvm/bin/llvm-tblgen" \
    "-DSWIFT_PATH_TO_CMARK_SOURCE=$checkout/cmark" \
    "-DSWIFT_PATH_TO_CMARK_BUILD=$cmark_build" \
    "-DSWIFT_NATIVE_LLVM_TOOLS_PATH=$host_llvm/bin" \
    "-DSWIFT_NATIVE_CLANG_TOOLS_PATH=$host_llvm/bin" \
    "-DSWIFT_NATIVE_SWIFT_TOOLS_PATH=$host_swift/bin" \
    "-DCMAKE_Swift_COMPILER=$host_swift/bin/swiftc" \
    -DCMAKE_Swift_COMPILER_WORKS=TRUE \
    -DSWIFT_BUILD_RUNTIME_WITH_HOST_COMPILER=TRUE \
    "-DSWIFT_KANDELO_SYSROOT_PATH=$WASM_POSIX_SYSROOT" \
    "-DUUID_INCLUDE_DIR=$libuuid/include" "-DUUID_LIBRARY=$libuuid/lib/libuuid.a" \
    -DSWIFT_ENABLE_SWIFT_IN_SWIFT=ON -DBOOTSTRAPPING_MODE=BOOTSTRAPPING \
    "-DSWIFT_COMPILER_SOURCES_SDK_FLAGS=-sdk;$WASM_POSIX_SYSROOT;$target_args;$importer_args" \
    "-DSWIFT_STDLIB_EXTRA_SWIFT_COMPILE_FLAGS=$target_args" \
    -DSWIFT_BUILD_SWIFT_SYNTAX=OFF -DSWIFT_BUILD_REGEX_PARSER_IN_COMPILER=OFF \
    -DSWIFT_INCLUDE_TOOLS=ON -DSWIFT_INCLUDE_TESTS=OFF -DSWIFT_INCLUDE_DOCS=OFF \
    -DSWIFT_BUILD_REMOTE_MIRROR=OFF -DSWIFT_BUILD_SOURCEKIT=OFF \
    -DSWIFT_TOOL_LIBSWIFTSCAN_BUILD=OFF \
    -DSWIFT_SDKS=KANDELO -DSWIFT_PRIMARY_VARIANT_SDK=KANDELO \
    -DSWIFT_PRIMARY_VARIANT_ARCH=wasm32 \
    -DSWIFT_BUILD_STATIC_STDLIB=FALSE -DSWIFT_BUILD_DYNAMIC_STDLIB=TRUE \
    -DSWIFT_BUILD_STATIC_SDK_OVERLAY=FALSE -DSWIFT_BUILD_DYNAMIC_SDK_OVERLAY=TRUE \
    -DSWIFT_BUILD_TEST_SUPPORT_MODULES=FALSE -DSWIFT_STDLIB_BUILD_PRIVATE=FALSE \
    -DSWIFT_STDLIB_STABLE_ABI=TRUE -DSWIFT_STDLIB_TRACING=FALSE \
    -DSWIFT_STDLIB_HAS_ASLR=FALSE -DSWIFT_STDLIB_HAS_DLADDR=FALSE \
    -DSWIFT_STDLIB_INSTALL_PARENT_MODULE_FOR_SHIMS=FALSE \
    -DSWIFT_STDLIB_SUPPORTS_BACKTRACE_REPORTING=FALSE \
    -DSWIFT_STDLIB_COMPACT_ABSOLUTE_FUNCTION_POINTER=TRUE \
    -DSWIFT_RUNTIME_CRASH_REPORTER_CLIENT=FALSE \
    -DSWIFT_ENABLE_DISPATCH=FALSE -DSWIFT_ENABLE_BACKTRACING=FALSE \
    -DSWIFT_ENABLE_EXPERIMENTAL_CONCURRENCY=FALSE \
    -DSWIFT_ENABLE_EXPERIMENTAL_DISTRIBUTED=FALSE \
    -DSWIFT_ENABLE_EXPERIMENTAL_STRING_PROCESSING=FALSE \
    -DSWIFT_ENABLE_EXPERIMENTAL_CXX_INTEROP=FALSE \
    -DSWIFT_ENABLE_SYNCHRONIZATION=FALSE -DSWIFT_ENABLE_VOLATILE=FALSE \
    -DSWIFT_ENABLE_EXPERIMENTAL_OBSERVATION=FALSE \
    -DSWIFT_ENABLE_EXPERIMENTAL_DIFFERENTIABLE_PROGRAMMING=FALSE \
    -DSWIFT_SHOULD_BUILD_EMBEDDED_STDLIB=FALSE \
    -DLLVM_ENABLE_ASSERTIONS=OFF
ninja -C "$swift_build" -j "$jobs" swift-frontend stdlib sdk-overlay

# --- Guest output -----------------------------------------------------------
# A tree rooted at /usr: bin/swift-frontend, prepared like every Kandelo
# executable (fork instrumentation and the program ABI stamp), the standard
# library, its overlays, Clang's builtin headers, share/swift/swiftc-target.args,
# which Swift compiles for Kandelo pass, and the upstream licenses.
stage="$work/install"
rm -rf "$stage"
for component in stdlib sdk-overlay clang-builtin-headers; do
    DESTDIR="$stage" cmake --install "$swift_build" --prefix /usr --component "$component"
done
mkdir -p "$stage/usr/bin" "$stage/usr/share/swift"
cp "$repo/sdk/swift/swiftc-target.args" "$stage/usr/share/swift/"
licenses="$stage/usr/share/licenses"
# The license of Swift's LLVM goes under swift/, not a shared llvm/
# directory: the SDK image's clang owns that path, and another optional
# compiler built on LLVM (LDC) would collide with it in a shell that adds both.
mkdir -p "$licenses/swift" "$licenses/cmark"
install -m 0644 "$checkout/swift/LICENSE.txt" "$licenses/swift/LICENSE.txt"
install -m 0644 "$checkout/llvm-project/llvm/LICENSE.TXT" "$licenses/swift/LLVM-LICENSE.TXT"
install -m 0644 "$checkout/cmark/COPYING" "$licenses/cmark/COPYING"
scripts/run-wasm-fork-instrument.sh "$swift_build/bin/swift-frontend.wasm" \
    -o "$stage/usr/bin/swift-frontend"
REPO_ROOT="$repo"
source scripts/abi-contract-stamp.sh
abi_contract_stamp_prepare
abi_contract_stamp "$stage/usr/bin/swift-frontend"
chmod 0755 "$stage/usr/bin/swift-frontend"
printf '%s\n' "$stage/usr"
