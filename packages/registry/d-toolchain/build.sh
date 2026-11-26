#!/usr/bin/env bash
# The LDC D compiler, its runtime and DUB for Kandelo guests, as one archive
# the shell mounts at /usr.
#
# WHY the D runtime is built inside Kandelo: LDC evaluates compile-time
# `real` arithmetic in the host's `real` (dmd/root/longdouble.d; its only
# software type emulates x87 and needs an x86 host). Kandelo's `real` is
# binary128, which a native compiler matches only on hosts whose own `real`
# is binary128, such as ARM64 Linux; on ARM64 macOS `real` is 64-bit and
# rounds away valid constants. The guest compiler runs on Kandelo, where
# `real` is the target's binary128 on every build machine. So:
#
#   0. A host-side cross LDC and a bootstrap runtime build the guest
#      compiler. The bootstrap runtime is never shipped.
#   1. The guest LLVM 22 WebAssembly backend and the guest ldc2.
#   2. Inside Kandelo, the guest ldc2 checks binary128 compile-time
#      evaluation and builds the shipped DRuntime and Phobos.
#   3. ldc2, DUB and the linker entry point link against that runtime.
#
# Each step leaves a stamp in the work directory. A resolver build always
# starts empty; a hand run that keeps its work directory resumes after the
# last completed step.
set -euo pipefail

recipe_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
repo="$(cd "$recipe_dir/../../.." && pwd -P)"
# package-build-roots.sh resolves source dependencies relative to REPO_ROOT.
export REPO_ROOT="$repo"
source "$repo/scripts/package-build-roots.sh"
kandelo_package_load_source_metadata "$recipe_dir"
kandelo_package_prepare_build_roots "$recipe_dir" wasm32
source "$repo/sdk/activate.sh"
source "$repo/scripts/abi-contract-stamp.sh"

for var in WASM_POSIX_DEP_LIBCXX_DIR WASM_POSIX_DEP_LIBCURL_DIR WASM_POSIX_DEP_OPENSSL_DIR \
    WASM_POSIX_DEP_ZLIB_DIR WASM_POSIX_DEP_KERNEL_DIR WASM_POSIX_DEP_KANDELO_BUILD_IMAGE_DIR; do
    : "${!var:?build d-toolchain through the package resolver ($var is unset)}"
done

work="$KANDELO_PACKAGE_WORK_DIR"
jobs="${KANDELO_D_BUILD_JOBS:-8}"
ldc_version=1.43.0
llvm_version=22.1.8
export WASM_POSIX_DEP_WORK_DIR="$work" WASM_POSIX_GLUE_DIR="$repo/libc/glue"
export WASM_POSIX_SYSROOT
WASM_POSIX_SYSROOT="$(kandelo_package_prepare_private_sysroot d-toolchain "${WASM_POSIX_SYSROOT:-$repo/sysroot}" libcxx)"

step_done() { [ -f "$work/.step-$1" ]; }
step_mark() { touch "$work/.step-$1"; }

# Host inputs from the dev shell: LDC's LLVM 22 (the flake's d-llvm) and a
# bootstrap D compiler, both pinned by flake.lock.
d_llvm="${KANDELO_D_LLVM_PREFIX:?d-toolchain needs the dev shell's KANDELO_D_LLVM_PREFIX (LLVM $llvm_version)}"
bootstrap="${KANDELO_D_BOOTSTRAP_LDMD2:?d-toolchain needs the dev shell's KANDELO_D_BOOTSTRAP_LDMD2}"
if [ "$("$d_llvm/bin/llvm-config" --version)" != "$llvm_version" ]; then
    echo "ERROR: d-toolchain needs LLVM $llvm_version at KANDELO_D_LLVM_PREFIX" >&2
    exit 1
fi

target_flags=(
    -mtriple=wasm32-unknown-kandelo-musl
    -mattr=+atomics,+bulk-memory,+mutable-globals
    --wasm-enable-eh
    --wasm-use-legacy-eh=false
)
ldc_source="$work/ldc"
llvm_source="$work/llvm"
dub_source="$work/dub"
host_ldc="$work/host-ldc"
continuation="$work/continuation/lib/libkandelo-continuation.a"

if ! step_done sources; then
    kandelo_package_stage_primary_source d-toolchain "$ldc_source" "$work"
    patch --batch --fuzz=0 -d "$ldc_source" -p1 < "$repo/sdk/d/ldc-$ldc_version-kandelo.patch"
    patch --batch --fuzz=0 -d "$ldc_source" -p1 < "$repo/sdk/d/ldc-$ldc_version-wasm-eh.patch"
    kandelo_package_stage_source_dependency llvm-22-source "$llvm_source" "$work"
    patch --batch --fuzz=0 -p1 -d "$llvm_source" < "$repo/packages/registry/clang/patches/0004-wasm-path-statvfs.patch"
    # LLVM launches its tools through posix_spawn only, so ldc2 has no fork
    # path (the patch header explains why that matters for its frames).
    patch --batch --fuzz=0 -p1 -d "$llvm_source" < "$repo/sdk/d/llvm-$llvm_version-kandelo-spawn.patch"
    kandelo_package_stage_source_dependency dub-source "$dub_source" "$work"
    patch --batch --fuzz=0 -p1 -d "$dub_source" < "$repo/sdk/d/dub-$ldc_version-sdlang-without-fiber.patch"
    step_mark sources
fi

# --- 0. Host cross compiler and bootstrap runtime ---------------------------
if ! step_done host-ldc; then
    cmake -S "$ldc_source" -B "$host_ldc" -G Ninja \
        -DCMAKE_BUILD_TYPE=Release -DD_COMPILER="$bootstrap" \
        -DLLVM_CONFIG="$d_llvm/bin/llvm-config" \
        -DLDC_BUILD_RUNTIME=OFF -DLDC_ENABLE_PLUGINS=OFF -DLDC_INSTALL_LTOPLUGIN=OFF
    cmake --build "$host_ldc" --target ldc2 ldmd2 --parallel "$jobs"
    step_mark host-ldc
fi

if ! step_done continuation; then
    mkdir -p "$(dirname "$continuation")"
    wasm32posix-cc -O2 -pthread -fno-lto -c "$repo/sdk/kandelo/continuation/continuation.c" -o "$work/continuation/continuation.o"
    wasm32posix-cc -O2 -pthread -fno-lto -c "$repo/sdk/kandelo/continuation/link.c" -o "$work/continuation/link.o"
    wasm32posix-ar rcs "$continuation" "$work/continuation/continuation.o" "$work/continuation/link.o"
    step_mark continuation
fi

# Runtime CMake arguments shared by the bootstrap and the guest build.
runtime_args() {
    local ldc="$1" continuation_library="$2"
    printf '%s\n' \
        -DCMAKE_BUILD_TYPE=Release -DBUILD_SHARED_LIBS=OFF -DRT_ARCHIVE_WITH_LDC=OFF \
        "-DLDC_EXE_FULL=$ldc" -DDMDFE_MINOR_VERSION=113 -DDMDFE_PATCH_VERSION=0 \
        '-DTARGET_SYSTEM=Kandelo;UNIX;musl' \
        "-DKANDELO_CONTINUATION_LIBRARY:FILEPATH=$continuation_library" \
        "-DD_EXTRA_FLAGS=$(IFS=';'; printf '%s' "${target_flags[*]}")"
}

bootstrap_runtime="$work/runtime-bootstrap"
if ! step_done bootstrap-runtime; then
    mapfile -t args < <(runtime_args "$host_ldc/bin/ldc2" "$continuation")
    cmake -S "$ldc_source/runtime" -B "$bootstrap_runtime" -G Ninja \
        "-DCMAKE_TOOLCHAIN_FILE=$repo/sdk/cmake/kandelo-toolchain.cmake" "${args[@]}"
    cmake --build "$bootstrap_runtime" --target druntime-ldc phobos2-ldc --parallel "$jobs"
    step_mark bootstrap-runtime
fi

# --- 1. Guest LLVM and guest ldc2 --------------------------------------------
# Wasm tail calls let a tail call reuse the caller's engine frame. The DMD
# frontend recurses deeply and WebKit gives a first call far less Wasm stack
# than Chromium or Node (docs/browser-support.md, "Engine stack depth").
tail_calls=-mtail-call
cross=(
    -DCMAKE_BUILD_TYPE=MinSizeRel -DCMAKE_SYSTEM_NAME=Kandelo
    "-DCMAKE_MODULE_PATH=$repo/sdk/cmake" -DCMAKE_SYSTEM_PROCESSOR=wasm32
    -DCMAKE_TRY_COMPILE_TARGET_TYPE=STATIC_LIBRARY
    "-DCMAKE_C_COMPILER=$(command -v wasm32posix-cc)"
    "-DCMAKE_CXX_COMPILER=$(command -v wasm32posix-c++)"
    "-DCMAKE_AR=$(command -v wasm32posix-ar)"
    "-DCMAKE_RANLIB=$(command -v wasm32posix-ranlib)"
)
guest_llvm="$work/guest-llvm"
if ! step_done guest-llvm; then
    cmake -G Ninja -S "$llvm_source/llvm" -B "$guest_llvm" "${cross[@]}" \
        "-DCMAKE_C_FLAGS=-O1 -g0 $tail_calls -include endian.h" \
        "-DCMAKE_CXX_FLAGS=-O1 -g0 $tail_calls -fno-exceptions -fno-rtti -include endian.h" \
        -DCMAKE_FIND_ROOT_PATH_MODE_PROGRAM=NEVER -DCMAKE_FIND_ROOT_PATH_MODE_LIBRARY=ONLY \
        -DCMAKE_FIND_ROOT_PATH_MODE_INCLUDE=ONLY -DLLVM_TARGETS_TO_BUILD=WebAssembly \
        "-DLLVM_TABLEGEN=$d_llvm/bin/llvm-tblgen" \
        -DLLVM_HOST_TRIPLE=wasm32-unknown-kandelo-musl \
        -DLLVM_DEFAULT_TARGET_TRIPLE=wasm32-unknown-kandelo-musl \
        -DLLVM_INCLUDE_TESTS=OFF -DLLVM_INCLUDE_BENCHMARKS=OFF \
        -DLLVM_INCLUDE_EXAMPLES=OFF -DLLVM_INCLUDE_UTILS=OFF \
        -DLLVM_ENABLE_ZLIB=OFF -DLLVM_ENABLE_ZSTD=OFF -DLLVM_ENABLE_LIBXML2=OFF \
        -DLLVM_ENABLE_TERMINFO=OFF -DLLVM_ENABLE_LIBEDIT=OFF -DLLVM_ENABLE_BACKTRACES=OFF \
        -DLLVM_ENABLE_ASSERTIONS=OFF -DLLVM_ENABLE_THREADS=ON \
        -DLLVM_ENABLE_EH=OFF -DLLVM_ENABLE_RTTI=OFF \
        -DLLVM_BUILD_LLVM_DYLIB=OFF -DLLVM_LINK_LLVM_DYLIB=OFF -DBUILD_SHARED_LIBS=OFF
    cmake --build "$guest_llvm" --target llvm-libraries --parallel "$jobs"
    step_mark guest-llvm
fi

guest_source="$work/ldc-guest"
guest_ldc="$work/guest-ldc"
# Configure the guest compiler's build against one runtime directory.
# -O0 at the link (after MinSizeRel's -Os) stops clang from scheduling its
# post-link wasm-opt, whose inlining enlarges frames past WebKit's first-tier
# Wasm stack; prepare_guest_ldc optimizes without inlining instead.
configure_guest_ldc() {
    local libraries="$1"
    local flags="-conf= --mtriple=wasm32-unknown-kandelo-musl --mattr=+atomics,+bulk-memory,+mutable-globals,+tail-call"
    flags+=" --wasm-enable-eh --wasm-use-legacy-eh=false -gcc=wasm32posix-cc"
    flags+=" -I='$ldc_source/runtime/druntime/src' -I='$ldc_source/runtime/phobos' -I='$host_ldc/import'"
    cmake -G Ninja -S "$guest_source" -B "$guest_ldc" "${cross[@]}" \
        "-DCMAKE_CXX_FLAGS=$tail_calls -fno-rtti -fno-exceptions -include endian.h" \
        '-DCMAKE_EXE_LINKER_FLAGS=-Wl,--threads=1 -pthread -O0' \
        "-DLLVM_DIR=$guest_llvm/lib/cmake/llvm" \
        "-DD_COMPILER=$host_ldc/bin/ldmd2" "-DD_COMPILER_FLAGS=$flags" \
        "-DD_LINKER_ARGS=$libraries/libphobos2-ldc.a;$libraries/libdruntime-ldc.a;$continuation;-lm" \
        -DLDC_BUILD_RUNTIME=OFF -DLDC_ENABLE_PLUGINS=OFF -DLDC_INSTALL_LTOPLUGIN=OFF
}
if ! step_done guest-ldc; then
    rm -rf "$guest_source"
    cp -R "$ldc_source" "$guest_source"
    patch --batch --fuzz=0 -p1 -d "$guest_source" < "$repo/sdk/d/ldc-$ldc_version-guest.patch"
    configure_guest_ldc "$bootstrap_runtime/lib"
    cmake --build "$guest_ldc" --target ldc2 --parallel "$jobs"
    step_mark guest-ldc
fi

# ldc2 has no fork path once LLVM spawns its tools and DRuntime has no
# fork-based marking, so the instrumenter leaves it unchanged and skips its
# own wasm-opt. Optimize for size here without inlining, for the stack
# depth reason above.
# [RUNTIME-WORKAROUND: BINARYEN-133-CONSTRAINT-ANALYSIS] -Os schedules
# Binaryen 133's constraint-analysis pass, which aborts on some LLVM 23 code
# and measured no worthwhile win; Kandelo skips it everywhere until a
# re-measured decision (docs/future-improvements.md) says otherwise.
prepare_guest_ldc() {
    local output="$1"
    "$repo/scripts/run-wasm-fork-instrument.sh" "$guest_ldc/bin/ldc2.wasm" -o "$output.instrumented"
    wasm-opt "$output.instrumented" --no-inline='*' -Os \
        --skip-pass=constraint-analysis --strip-debug --strip-producers -o "$output"
    rm -f "$output.instrumented"
}

# --- 2. The shipped runtime, built inside Kandelo ---------------------------
workspace="$work/guest-runtime"
if ! step_done guest-runtime; then
    rm -rf "$workspace"
    mkdir -p "$workspace/bin" "$workspace/import" "$workspace/cmake"
    cp -R "$ldc_source/runtime" "$workspace/runtime"
    cp -R "$host_ldc/import/." "$workspace/import/"
    cp -R "$repo/sdk/cmake/." "$workspace/cmake/"
    cp "$continuation" "$workspace/libkandelo-continuation.a"
    cp "$repo/sdk/d/test/quad_precision.d" "$workspace/quad_precision.d"
    cp "$recipe_dir/guest-runtime.sh" "$workspace/guest-runtime.sh"
    prepare_guest_ldc "$workspace/bin/ldc2"
    source "$repo/scripts/guest-build.sh"
    kandelo_guest_build --workspace "$workspace" --timeout-ms 7200000 \
        --env "KANDELO_D_BUILD_JOBS=$jobs" -- /bin/bash /build/guest-runtime.sh
    step_mark guest-runtime
fi
runtime_libraries="$workspace/runtime-build/lib"
for library in libdruntime-ldc.a libphobos2-ldc.a; do
    [ -s "$runtime_libraries/$library" ] || { echo "ERROR: the guest runtime build produced no $library" >&2; exit 1; }
done

# --- 3. Link the shipped tools against the guest-built runtime --------------
stage="$work/stage"
if ! step_done relink; then
    rm -f "$guest_ldc/bin/ldc2.wasm"
    configure_guest_ldc "$runtime_libraries"
    cmake --build "$guest_ldc" --target ldc2 --parallel "$jobs"
    step_mark relink
fi

# Compile and link a guest program with the host compiler and the shipped runtime.
build_guest_program() {
    local output="$1"; shift
    "$host_ldc/bin/ldc2" -conf= -O2 "${target_flags[@]}" \
        -I="$ldc_source/runtime/druntime/src" -I="$ldc_source/runtime/phobos" -I="$host_ldc/import" \
        -defaultlib=phobos2-ldc,druntime-ldc,kandelo-continuation \
        "-L-L$runtime_libraries" "-L-L$(dirname "$continuation")" \
        -gcc=wasm32posix-cc -Xcc=-pthread -of="$output.raw" "$@"
    "$repo/scripts/run-wasm-fork-instrument.sh" "$output.raw" -o "$output"
    rm -f "$output.raw"
    abi_contract_stamp "$output"
}

rm -rf "$stage"
mkdir -p "$stage"/{bin,libexec,lib/d,include/d,share/doc/d}
abi_contract_stamp_prepare
prepare_guest_ldc "$stage/bin/ldc2"
abi_contract_stamp "$stage/bin/ldc2"
install -m 0644 "$repo/sdk/d/ldc2.conf" "$stage/bin/ldc2.conf"
build_guest_program "$stage/libexec/kandelo-d-link" "$repo/sdk/d/guest-link.d"

# DUB, with the libcurl API Phobos binds through dlsym on the executable.
printf 'module dub.version_;\nenum dubVersion = "%s";\n' "$ldc_version" > "$dub_source/source/dub/version_.d"
curl_exports=()
for symbol in global_init global_cleanup version_info easy_init easy_setopt easy_perform \
    easy_getinfo easy_duphandle easy_strerror easy_pause easy_cleanup slist_append slist_free_all; do
    curl_exports+=("-L--export=curl_$symbol")
done
(cd "$dub_source" && build_guest_program "$stage/bin/dub" \
    -d-version=DubUseCurl -d-version=DubApplication -I=source -L-ldl "${curl_exports[@]}" \
    @build-files.txt "$WASM_POSIX_DEP_LIBCURL_DIR/lib/libcurl.a" \
    "$WASM_POSIX_DEP_OPENSSL_DIR/lib/libssl.a" "$WASM_POSIX_DEP_OPENSSL_DIR/lib/libcrypto.a" \
    "$WASM_POSIX_DEP_ZLIB_DIR/lib/libz.a")

cp -R "$ldc_source/runtime/druntime/src" "$stage/include/d/druntime"
cp -R "$ldc_source/runtime/phobos" "$stage/include/d/phobos"
cp -R "$host_ldc/import" "$stage/include/d/ldc"
cp "$runtime_libraries/libphobos2-ldc.a" "$runtime_libraries/libdruntime-ldc.a" "$continuation" "$stage/lib/d/"

# The linker entry point links this object into every guest program, so it
# carries the program ABI digest the kernel checks.
digest="$("$KANDELO_ABI_STAMP_XTASK" abi-program-digest "$repo/abi/snapshot.json")"
python3 - "$digest" "$work/kandelo-abi.s" <<'PY'
from pathlib import Path
import sys

digest = bytes.fromhex(sys.argv[1])
if len(digest) != 32:
    raise SystemExit("invalid Kandelo program ABI digest")
data = ",".join(str(value) for value in digest)
Path(sys.argv[2]).write_text('.section .custom_section.kandelo.abi.contract,"",@\n.byte ' + data + '\n')
PY
wasm32posix-cc -c "$work/kandelo-abi.s" -o "$stage/lib/d/kandelo-abi.o"
cp "$ldc_source/LICENSE" "$stage/share/doc/d/LICENSE"
chmod 0755 "$stage/bin/ldc2" "$stage/bin/dub" "$stage/libexec/kandelo-d-link"

bundle="$work/d.zip"
bash "$repo/images/vfs/scripts/create-deterministic-zip.sh" "$stage" "$bundle"
export WASM_POSIX_INSTALL_LOCAL_MIRROR=0 WASM_POSIX_INSTALL_FORK_INSTRUMENTATION=disabled
source "$repo/scripts/install-local-binary.sh"
install_local_binary d-toolchain "$bundle" d.zip
