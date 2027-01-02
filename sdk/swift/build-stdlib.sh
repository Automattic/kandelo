#!/usr/bin/env bash
# Build the Swift runtime and standard library for Kandelo's wasm32 musl
# target. Run from the repository dev shell so the Kandelo C/C++ SDK compiles
# the runtime's C and C++ sources with the ordinary Kandelo compile contract.
#
# usage: sdk/swift/build-stdlib.sh <patched-swift-source> <host-toolchain-build> \
#            <libcxx-package-dir> <build-dir> <install-dir>
#
# <host-toolchain-build> is the build-script output directory that holds
# llvm-<host> and swift-<host>, built from the same patched Swift source.
set -euo pipefail

if [ "$#" -ne 5 ]; then
    sed -n '6,9p' "$0" >&2
    exit 2
fi

swift_source=$(cd "$1" && pwd)
host_build=$(cd "$2" && pwd)
libcxx=$(cd "$3" && pwd)
build_dir=$4
install_dir=$5
repo=$(cd "$(dirname "$0")/../.." && pwd)
sysroot="$repo/sysroot"

host_llvm=$(find "$host_build" -maxdepth 1 -type d -name 'llvm-*' | head -n 1)
host_swift=$(find "$host_build" -maxdepth 1 -type d -name 'swift-*' | head -n 1)
for path in "$host_llvm/lib/cmake/llvm" "$host_swift/bin/swiftc" \
    "$libcxx/include/c++/v1/__config_site" "$sysroot/lib/libc.a"; do
    if [ ! -e "$path" ]; then
        echo "build-stdlib.sh: missing $path" >&2
        exit 1
    fi
done
for tool in wasm32-kandelo-cc wasm32-kandelo-c++ wasm32-kandelo-ar wasm32-kandelo-ranlib \
    cmake ninja; do
    command -v "$tool" >/dev/null || {
        echo "build-stdlib.sh: $tool is not on PATH; run from scripts/dev-shell.sh" >&2
        exit 1
    }
done

cxx_flags="-isystem $libcxx/include/c++/v1"
# Swift takes its Wasm target features from its Clang importer, so the Swift
# sources get the target part of the C SDK's compile contract this way.
swift_flags=$(paste -sd ';' "$repo/sdk/swift/swiftc-target.args")

# The runtime build reads LLVM's CMake package. Configure, without building,
# an LLVM tree for this target with host-only dependencies disabled, as
# Swift's own WebAssembly runtime builds do; the host LLVM package would
# require a target zlib.
llvm_config_dir="$build_dir/llvm-config"
cmake -G Ninja -S "$swift_source/../llvm-project/llvm" -B "$llvm_config_dir" \
    -DCMAKE_BUILD_TYPE=Release \
    -DLLVM_TARGETS_TO_BUILD=WebAssembly \
    -DLLVM_ENABLE_ZLIB=FALSE \
    -DLLVM_ENABLE_ZSTD=FALSE \
    -DLLVM_ENABLE_LIBXML2=FALSE \
    -DLLVM_ENABLE_LIBEDIT=FALSE \
    -DLLVM_ENABLE_TERMINFO=FALSE \
    -DLLVM_INCLUDE_TESTS=FALSE \
    -DLLVM_INCLUDE_BENCHMARKS=FALSE \
    -DLLVM_INCLUDE_EXAMPLES=FALSE

# The Kandelo SDK is static only: Swift's CMake builds the library variants it
# would otherwise make shared as static archives under lib/swift_static.
# Requesting the separate static variant as well would build each twice.
cmake -G Ninja -S "$swift_source" -B "$build_dir/stdlib" \
    -DCMAKE_BUILD_TYPE=Release \
    -DCMAKE_INSTALL_PREFIX=/usr \
    -DCMAKE_TOOLCHAIN_FILE="$repo/sdk/cmake/kandelo-toolchain.cmake" \
    -DCMAKE_Swift_COMPILER="$host_swift/bin/swiftc" \
    -DCMAKE_CXX_FLAGS="$cxx_flags" \
    -DSWIFT_STDLIB_EXTRA_SWIFT_COMPILE_FLAGS="$swift_flags" \
    -DCMAKE_C_COMPILER_WORKS=TRUE \
    -DCMAKE_CXX_COMPILER_WORKS=TRUE \
    -DCMAKE_Swift_COMPILER_WORKS=TRUE \
    -DLLVM_COMPILER_CHECKED=TRUE \
    -DLLVM_DIR="$llvm_config_dir/lib/cmake/llvm" \
    -DSWIFT_BUILD_RUNTIME_WITH_HOST_COMPILER=TRUE \
    -DSWIFT_NATIVE_SWIFT_TOOLS_PATH="$host_swift/bin" \
    -DSWIFT_NATIVE_CLANG_TOOLS_PATH="$host_llvm/bin" \
    -DSWIFT_NATIVE_LLVM_TOOLS_PATH="$host_llvm/bin" \
    -DSWIFT_INCLUDE_TOOLS=FALSE \
    -DSWIFT_INCLUDE_DOCS=FALSE \
    -DSWIFT_INCLUDE_TESTS=FALSE \
    -DSWIFT_BUILD_TEST_SUPPORT_MODULES=FALSE \
    -DSWIFT_STDLIB_BUILD_PRIVATE=FALSE \
    -DSWIFT_BUILD_REMOTE_MIRROR=FALSE \
    -DSWIFT_BUILD_SOURCEKIT=FALSE \
    -DSWIFT_SDKS=KANDELO \
    -DSWIFT_PRIMARY_VARIANT_SDK=KANDELO \
    -DSWIFT_PRIMARY_VARIANT_ARCH=wasm32 \
    -DSWIFT_KANDELO_SYSROOT_PATH="$sysroot" \
    -DSWIFT_BUILD_STATIC_STDLIB=FALSE \
    -DSWIFT_BUILD_DYNAMIC_STDLIB=TRUE \
    -DSWIFT_BUILD_STATIC_SDK_OVERLAY=FALSE \
    -DSWIFT_BUILD_DYNAMIC_SDK_OVERLAY=TRUE \
    -DSWIFT_STDLIB_INSTALL_ONLY_CLANG_RESOURCE_HEADERS=TRUE \
    -DSWIFT_STDLIB_STABLE_ABI=TRUE \
    -DSWIFT_STDLIB_TRACING=FALSE \
    -DSWIFT_STDLIB_HAS_ASLR=FALSE \
    -DSWIFT_STDLIB_HAS_DLADDR=FALSE \
    -DSWIFT_STDLIB_INSTALL_PARENT_MODULE_FOR_SHIMS=FALSE \
    -DSWIFT_STDLIB_SUPPORTS_BACKTRACE_REPORTING=FALSE \
    -DSWIFT_STDLIB_COMPACT_ABSOLUTE_FUNCTION_POINTER=TRUE \
    -DSWIFT_RUNTIME_CRASH_REPORTER_CLIENT=FALSE \
    -DSWIFT_ENABLE_DISPATCH=FALSE \
    -DSWIFT_ENABLE_BACKTRACING=FALSE \
    -DSWIFT_ENABLE_EXPERIMENTAL_CONCURRENCY=FALSE \
    -DSWIFT_ENABLE_EXPERIMENTAL_DISTRIBUTED=FALSE \
    -DSWIFT_ENABLE_EXPERIMENTAL_STRING_PROCESSING=FALSE \
    -DSWIFT_ENABLE_EXPERIMENTAL_CXX_INTEROP=FALSE \
    -DSWIFT_ENABLE_SYNCHRONIZATION=FALSE \
    -DSWIFT_ENABLE_VOLATILE=FALSE \
    -DSWIFT_ENABLE_EXPERIMENTAL_OBSERVATION=FALSE \
    -DSWIFT_ENABLE_EXPERIMENTAL_DIFFERENTIABLE_PROGRAMMING=FALSE \
    -DSWIFT_SHOULD_BUILD_EMBEDDED_STDLIB=FALSE

cmake --build "$build_dir/stdlib"
DESTDIR="$install_dir" cmake --install "$build_dir/stdlib"
echo "$install_dir/usr"
