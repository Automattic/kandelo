#!/usr/bin/env bash
# Build the Kandelo-patched Swift compiler for the build machine. Run from the
# repository dev shell. The script prints the build directory, which holds
# llvm-host, cmark-host and swift-host; build-guest.sh and build-stdlib.sh take
# it as their <host-build>.
#
# usage: sdk/swift/build-host.sh <checkout> <bootstrap-swift> <host-build>
#
# <checkout> holds the patched swift, llvm-project and cmark sources
# (prepare-sources.sh). <bootstrap-swift> is an unpatched Swift 6.4.2
# toolchain prefix, the flake's swift-bootstrap package. Swift's compiler is
# partly written in Swift, so an existing Swift compiler compiles those parts
# (Swift's HOSTTOOLS bootstrapping). Everything else is compiled by the dev
# shell's C and C++ compiler.
#
# The compiler this builds only needs to emit WebAssembly for Kandelo: it
# compiles the guest standard library and the guest compiler's Swift-written
# modules. It is built without a host standard library, swift-syntax (macros),
# SourceKit or the dependency-scanning library.
set -euo pipefail

if [ "$#" -ne 3 ]; then
    sed -n '7p' "$0" >&2
    exit 2
fi

checkout=$(cd "$1" && pwd)
bootstrap=$(cd "$2" && pwd)
mkdir -p "$3"
out=$(cd "$3" && pwd)
jobs=${KANDELO_SWIFT_BUILD_JOBS:-8}

for tool in cc c++ cmake ninja python3; do
    command -v "$tool" >/dev/null || {
        echo "build-host.sh: $tool is not on PATH; run from scripts/dev-shell.sh" >&2
        exit 1
    }
done
if ! "$bootstrap/bin/swiftc" --version 2>&1 | grep -q 'Swift version 6\.4\.2'; then
    echo "build-host.sh: $bootstrap/bin/swiftc is not Swift 6.4.2" >&2
    exit 1
fi

host_llvm="$out/llvm-host"
host_cmark="$out/cmark-host"
host_swift="$out/swift-host"

# --- LLVM and Clang ----------------------------------------------------------
# Swift's own fork of LLVM, which the compiler's C++ and its Clang importer
# link. Only the libraries, TableGen, Clang's builtin headers and the clang
# executable, which Swift's CMake uses as its prebuilt Clang, are built. The
# compiler only emits WebAssembly, but it also describes its default (build
# machine) target, which CMake asks for when it identifies a Swift compiler.
cmake -G Ninja -S "$checkout/llvm-project/llvm" -B "$host_llvm" \
    -DCMAKE_BUILD_TYPE=Release \
    -DCMAKE_C_COMPILER=cc -DCMAKE_CXX_COMPILER=c++ \
    -DLLVM_ENABLE_PROJECTS=clang "-DLLVM_TARGETS_TO_BUILD=host;WebAssembly" \
    -DLLVM_APPEND_VC_REV=OFF -DLLVM_ENABLE_ASSERTIONS=OFF \
    -DLLVM_BUILD_TOOLS=OFF \
    -DLLVM_INCLUDE_TESTS=OFF -DCLANG_INCLUDE_TESTS=OFF \
    -DLLVM_INCLUDE_BENCHMARKS=OFF -DLLVM_INCLUDE_EXAMPLES=OFF \
    -DLLVM_INCLUDE_DOCS=OFF -DCLANG_INCLUDE_DOCS=OFF \
    -DLLVM_ENABLE_ZLIB=OFF -DLLVM_ENABLE_ZSTD=OFF -DLLVM_ENABLE_LIBXML2=OFF \
    -DLLVM_ENABLE_LIBEDIT=OFF -DLLVM_ENABLE_TERMINFO=OFF -DLLVM_ENABLE_BINDINGS=OFF \
    -DCLANG_ENABLE_STATIC_ANALYZER=OFF -DCLANG_PLUGIN_SUPPORT=OFF
llvm_libraries=$(ninja -C "$host_llvm" -t targets all |
    sed -n 's|^\(lib/lib[A-Za-z0-9_]*\.a\): .*|\1|p' | sort -u)
# shellcheck disable=SC2086 # one target per word
ninja -C "$host_llvm" -j "$jobs" $llvm_libraries \
    llvm-tblgen clang-tblgen clang-resource-headers clang

# --- cmark, Swift's Markdown parser for documentation comments ---------------
cmake -G Ninja -S "$checkout/cmark" -B "$host_cmark" \
    -DCMAKE_BUILD_TYPE=Release -DCMAKE_C_COMPILER=cc -DCMAKE_CXX_COMPILER=c++ \
    -DBUILD_TESTING=OFF -DCMARK_THREADING=OFF
cmake --build "$host_cmark" --target libcmark-gfm --parallel "$jobs"

# --- The Swift compiler -------------------------------------------------------
# Without a host standard library, Swift still configures its toolchain
# back-deployment libraries for macOS unless told not to; they are not needed.
# The Clang above is prebuilt as far as Swift's CMake is concerned (naming its
# tools path says so): it is a separate project, so its `clang` target does
# not exist here. libSwiftScan
# (for the separate swift-driver) and libStaticMirror name that target
# unconditionally and are not needed either.
darwin_args=()
if [ "$(uname -s)" = Darwin ]; then
    darwin_args=("-DSWIFT_DARWIN_SUPPORTED_ARCHS=$(uname -m)")
fi
cmake -G Ninja -S "$checkout/swift" -B "$host_swift" \
    -DCMAKE_BUILD_TYPE=Release \
    -DCMAKE_C_COMPILER=cc -DCMAKE_CXX_COMPILER=c++ \
    "-DCMAKE_Swift_COMPILER=$bootstrap/bin/swiftc" \
    "-DLLVM_DIR=$host_llvm/lib/cmake/llvm" \
    "-DClang_DIR=$host_llvm/lib/cmake/clang" \
    "-DSWIFT_PATH_TO_CMARK_SOURCE=$checkout/cmark" \
    "-DSWIFT_PATH_TO_CMARK_BUILD=$host_cmark" \
    -DSWIFT_ENABLE_SWIFT_IN_SWIFT=ON -DBOOTSTRAPPING_MODE=HOSTTOOLS \
    -DSWIFT_BUILD_SWIFT_SYNTAX=OFF -DSWIFT_BUILD_REGEX_PARSER_IN_COMPILER=OFF \
    -DSWIFT_INCLUDE_TOOLS=ON -DSWIFT_INCLUDE_TESTS=OFF -DSWIFT_INCLUDE_DOCS=OFF \
    -DSWIFT_BUILD_REMOTE_MIRROR=OFF -DSWIFT_BUILD_SOURCEKIT=OFF \
    -DSWIFT_BUILD_STATIC_STDLIB=FALSE -DSWIFT_BUILD_DYNAMIC_STDLIB=FALSE \
    -DSWIFT_BUILD_STATIC_SDK_OVERLAY=FALSE -DSWIFT_BUILD_DYNAMIC_SDK_OVERLAY=FALSE \
    -DSWIFT_BUILD_STDLIB_EXTRA_TOOLCHAIN_CONTENT=OFF \
    "-DSWIFT_NATIVE_CLANG_TOOLS_PATH=$host_llvm/bin" \
    -DSWIFT_TOOL_LIBSWIFTSCAN_BUILD=OFF -DSWIFT_TOOL_LIBSTATICMIRROR_BUILD=OFF \
    -DSWIFT_ENABLE_DISPATCH=FALSE -DLLVM_ENABLE_ASSERTIONS=OFF \
    ${darwin_args[@]+"${darwin_args[@]}"}
ninja -C "$host_swift" -j "$jobs" swift-frontend swift-def-to-strings-converter
echo "$out"
