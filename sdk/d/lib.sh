#!/usr/bin/env bash
# Build steps for Kandelo's D toolchain, shared by the development scripts
# in this directory (build.sh, build-guest.sh, build-dub.sh) and the
# d-browser-bundle package recipe. Source this file; do not execute it.
#
# Callers own their inputs: verified, unpacked sources (staged from the
# package manifests, so there is one version, URL and checksum contract),
# the bootstrap D compiler and the LLVM 22 build. These functions own
# what is done with them.
#
# Callers must have sourced sdk/activate.sh and set WASM_POSIX_SYSROOT.

KANDELO_D_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
KANDELO_D_REPO_ROOT="$(cd "$KANDELO_D_DIR/../.." && pwd -P)"
KANDELO_D_LDC_VERSION=1.43.0
KANDELO_D_LLVM_VERSION=22.1.8
KANDELO_D_DUB_VERSION=1.43.0

# Wasm tail calls let a call in tail position reuse the caller's engine
# frame. The DMD frontend recurses deeply, and WebKit gives a first call far
# less Wasm stack than Chromium or Node (docs/browser-support.md, "Engine
# stack depth"). The guest DUB compile passed on a first WebKit run only
# with tail calls. Kandelo's Wasm exception handling already needs newer
# engines than tail calls do, so this raises no browser requirement.
KANDELO_D_TAIL_CALLS=-mtail-call

kandelo_d_jobs() {
    printf '%s\n' "${KANDELO_D_BUILD_JOBS:-4}"
}

kandelo_d_prepare_abi_stamp() {
    REPO_ROOT="$KANDELO_D_REPO_ROOT" source "$KANDELO_D_REPO_ROOT/scripts/abi-contract-stamp.sh"
    REPO_ROOT="$KANDELO_D_REPO_ROOT" abi_contract_stamp_prepare
}

kandelo_d_require_llvm() {
    local llvm_config="$1" version
    version="$("$llvm_config" --version)" || return
    if [[ "$version" != "$KANDELO_D_LLVM_VERSION" ]]; then
        printf 'The D toolchain requires LLVM %s; %s reports %s.\n' \
            "$KANDELO_D_LLVM_VERSION" "$llvm_config" "$version" >&2
        return 2
    fi
}

# Copy a verified LDC source tree to <dest> and apply the Kandelo patches
# every LDC build here uses.
kandelo_d_prepare_ldc_source() {
    local pristine="$1" dest="$2"
    mkdir "$dest" || return
    cp -R "$pristine/." "$dest/" || return
    chmod -R u+w "$dest" || return
    patch --batch --fuzz=0 -d "$dest" -p1 < "$KANDELO_D_DIR/ldc-$KANDELO_D_LDC_VERSION-kandelo.patch" || return
    patch --batch --fuzz=0 -d "$dest" -p1 < "$KANDELO_D_DIR/ldc-$KANDELO_D_LDC_VERSION-wasm-eh.patch"
}

# Copy the parts of a verified llvm-project tree that LLVM's own build
# reads to <dest> and apply the Kandelo patches. Both patches act only on a
# wasm or Kandelo target, so one tree serves native and guest builds.
kandelo_d_prepare_llvm_source() {
    local pristine="$1" dest="$2" part
    mkdir "$dest" || return
    for part in llvm cmake third-party; do
        cp -R "$pristine/$part" "$dest/$part" || return
    done
    chmod -R u+w "$dest" || return
    patch --batch --fuzz=0 -p1 -d "$dest" \
        < "$KANDELO_D_REPO_ROOT/packages/registry/clang/patches/0004-wasm-path-statvfs.patch" || return
    # LLVM launches the linker and other tools through posix_spawn only. Its
    # fork fallback lets a child that fails to redirect its streams return
    # into the compiler, so the fork instrumenter must keep every caller
    # resumable in a fork child: nearly all of ldc2. Kandelo's posix_spawn
    # creates the child without fork, so ldc2 has no fork path through LLVM.
    patch --batch --fuzz=0 -p1 -d "$dest" \
        < "$KANDELO_D_DIR/llvm-$KANDELO_D_LLVM_VERSION-kandelo-spawn.patch"
}

# Build the libraries, llvm-config and llvm-tblgen of LLVM for the build
# machine, with only the WebAssembly target. The host LDC links them, and
# the guest LLVM build runs this llvm-tblgen.
kandelo_d_build_native_llvm() {
    local llvm_source="$1" build="$2"
    cmake -G Ninja -S "$llvm_source/llvm" -B "$build" \
        -DCMAKE_BUILD_TYPE=Release -DCMAKE_C_COMPILER=cc -DCMAKE_CXX_COMPILER=c++ \
        -DLLVM_TARGETS_TO_BUILD=WebAssembly -DLLVM_APPEND_VC_REV=OFF \
        -DLLVM_INCLUDE_TESTS=OFF -DLLVM_INCLUDE_BENCHMARKS=OFF \
        -DLLVM_INCLUDE_EXAMPLES=OFF -DLLVM_ENABLE_BINDINGS=OFF \
        -DLLVM_ENABLE_ZLIB=OFF -DLLVM_ENABLE_ZSTD=OFF -DLLVM_ENABLE_LIBXML2=OFF \
        -DLLVM_ENABLE_TERMINFO=OFF -DLLVM_ENABLE_LIBEDIT=OFF \
        -DLLVM_ENABLE_ASSERTIONS=OFF -DLLVM_BUILD_LLVM_DYLIB=OFF \
        -DLLVM_LINK_LLVM_DYLIB=OFF -DBUILD_SHARED_LIBS=OFF || return
    cmake --build "$build" --target llvm-libraries llvm-config llvm-tblgen \
        --parallel "$(kandelo_d_jobs)" || return
    kandelo_d_require_llvm "$build/bin/llvm-config"
}

# The target flags every DRuntime, Phobos and probe compile here uses.
KANDELO_D_TARGET_FLAGS=(
    -mtriple=wasm32-unknown-kandelo-musl
    -mattr=+atomics,+bulk-memory,+mutable-globals
    --wasm-enable-eh
    --wasm-use-legacy-eh=false
)

# Build the build-machine LDC (ldc2 and ldmd2) in <sdk>/ldc-build from the
# patched source at <sdk>/release-src.
kandelo_d_build_host_ldc() {
    local sdk="$1" bootstrap="$2" llvm_config="$3"
    kandelo_d_require_llvm "$llvm_config" || return
    cmake -S "$sdk/release-src" -B "$sdk/ldc-build" -G Ninja \
        -DCMAKE_BUILD_TYPE=Release -DD_COMPILER="$bootstrap" \
        -DLLVM_CONFIG="$llvm_config" \
        -DLDC_BUILD_RUNTIME=OFF -DLDC_ENABLE_PLUGINS=OFF -DLDC_INSTALL_LTOPLUGIN=OFF || return
    cmake --build "$sdk/ldc-build" --target ldc2 ldmd2 --parallel "$(kandelo_d_jobs)"
}

# Stop unless the build-machine LDC in <sdk> keeps binary128 `real` values
# at compile time. LDC evaluates `real` in the build machine's long double,
# which is binary128 only on ARM64 Linux among the supported build
# machines. Only the development SDK (build.sh) needs this. The package
# builds DRuntime and Phobos inside Kandelo with the guest compiler
# instead (kandelo_d_build_runtime_in_guest).
kandelo_d_check_host_real() {
    local sdk="$1"
    "$sdk/ldc-build/bin/ldc2" -conf= -o- "${KANDELO_D_TARGET_FLAGS[@]}" \
        -I="$sdk/release-src/runtime/druntime/src" -I="$sdk/ldc-build/import" \
        "$KANDELO_D_DIR/test/quad_precision.d"
}

# Build the continuation library and the wasm32 DRuntime and Phobos in
# <sdk>/runtime-build with the build-machine LDC. Their compile-time `real`
# values are the build machine's long double (kandelo_d_check_host_real).
kandelo_d_build_host_runtime() {
    local sdk="$1" continuation continuation_library
    continuation="$KANDELO_D_REPO_ROOT/sdk/kandelo/continuation"
    continuation_library="$sdk/runtime-build/lib/libkandelo-continuation.a"
    mkdir -p "$(dirname "$continuation_library")" || return
    wasm32posix-cc -O2 -pthread -fno-lto -c "$continuation/continuation.c" -o "$sdk/continuation.o" || return
    wasm32posix-cc -O2 -pthread -fno-lto -c "$continuation/link.c" -o "$sdk/continuation-link.o" || return
    rm -f "$continuation_library"
    wasm32posix-ar rcs "$continuation_library" "$sdk/continuation.o" "$sdk/continuation-link.o" || return

    cmake -S "$sdk/release-src/runtime" -B "$sdk/runtime-build" -G Ninja \
        -DCMAKE_TOOLCHAIN_FILE="$KANDELO_D_REPO_ROOT/sdk/cmake/kandelo-toolchain.cmake" \
        -DLDC_EXE_FULL="$sdk/ldc-build/bin/ldc2" \
        -DDMDFE_MINOR_VERSION=113 -DDMDFE_PATCH_VERSION=0 \
        -DCMAKE_BUILD_TYPE=Release -DBUILD_SHARED_LIBS=OFF -DRT_ARCHIVE_WITH_LDC=OFF \
        '-DTARGET_SYSTEM=Kandelo;UNIX;musl' \
        "-DKANDELO_CONTINUATION_LIBRARY:FILEPATH=$continuation_library" \
        "-DD_EXTRA_FLAGS=$(IFS=';'; printf '%s' "${KANDELO_D_TARGET_FLAGS[*]}")" || return
    cmake --build "$sdk/runtime-build" --target druntime-ldc phobos2-ldc --parallel "$(kandelo_d_jobs)"
}

# Build the host LDC and the wasm32 DRuntime and Phobos in <sdk>, which
# must hold the patched source at <sdk>/release-src. This is the development
# SDK; it refuses a build machine without a binary128 long double.
kandelo_d_build_host_sdk() {
    local sdk="$1" bootstrap="$2" llvm_config="$3"
    kandelo_d_build_host_ldc "$sdk" "$bootstrap" "$llvm_config" || return
    kandelo_d_check_host_real "$sdk" || return
    kandelo_d_build_host_runtime "$sdk"
}

# Rebuild DRuntime and Phobos inside a Kandelo machine with <guest-ldc2>
# (from kandelo_d_prepare_guest_ldc) and replace the archives in
# <sdk>/runtime-build/lib with the results. The guest compiler's `real` is
# the target's binary128, so compile-time values come out the same on any
# build machine. <workspace> must be a new directory below
# WASM_POSIX_DEP_WORK_DIR; the machine mounts it at /build.
#
# The runtime's CMake project, configured and built on the build machine by
# kandelo_d_build_host_runtime, chooses the sources and flags. CMake and
# Ninja are not guest tools, so guest-runtime-makefile.py turns Ninja's
# command list into a Makefile with guest paths, which make runs in the
# guest. Needs the kernel and kandelo-build-image package dependencies
# (scripts/guest-build.sh).
kandelo_d_build_runtime_in_guest() {
    local sdk="$1" guest_ldc2="$2" workspace="$3" library check
    mkdir "$workspace" "$workspace/bin" || return
    install -m 0755 "$guest_ldc2" "$workspace/bin/ldc2" || return
    install -m 0644 "$KANDELO_D_DIR/test/quad_precision.d" "$workspace/quad_precision.d" || return
    ninja -C "$sdk/runtime-build" -t commands druntime-ldc phobos2-ldc \
        > "$workspace.commands" || return
    python3 "$KANDELO_D_DIR/guest-runtime-makefile.py" \
        --commands "$workspace.commands" \
        --map "$sdk/runtime-build=/build/out" \
        --map "$sdk/release-src/runtime=/deps/d-runtime" \
        --compiler "$sdk/ldc-build/bin/ldc2=/build/bin/ldc2" \
        --workdir /build/out --output "$workspace/runtime.mk" || return

    # The compile-time binary128 check runs in the guest compiler first, so
    # a compiler that rounds `real` stops the build before any library.
    check="/build/bin/ldc2 -conf= -o- ${KANDELO_D_TARGET_FLAGS[*]}"
    check+=" -I=/deps/d-runtime/druntime/src /build/quad_precision.d"
    source "$KANDELO_D_REPO_ROOT/scripts/guest-build.sh" || return
    kandelo_guest_build --workspace "$workspace" \
        --input /deps/d-runtime="$sdk/release-src/runtime" \
        -- /bin/sh -c "set -e; cd /build; $check; echo 'binary128 compile-time check passed'; make -j$(kandelo_d_jobs) -f runtime.mk" || return

    for library in libdruntime-ldc.a libphobos2-ldc.a; do
        install -m 0644 "$workspace/out/lib/$library" "$sdk/runtime-build/lib/$library" || return
    done
}

# The CMake arguments that cross-compile for the guest with the Kandelo SDK.
kandelo_d_cross_cmake_args() {
    KANDELO_D_CROSS_CMAKE_ARGS=(
        -DCMAKE_BUILD_TYPE=MinSizeRel -DCMAKE_SYSTEM_NAME=Kandelo
        "-DCMAKE_MODULE_PATH=$KANDELO_D_REPO_ROOT/sdk/cmake" -DCMAKE_SYSTEM_PROCESSOR=wasm32
        -DCMAKE_TRY_COMPILE_TARGET_TYPE=STATIC_LIBRARY
        "-DCMAKE_C_COMPILER=$(command -v wasm32posix-cc)"
        "-DCMAKE_CXX_COMPILER=$(command -v wasm32posix-c++)"
        "-DCMAKE_AR=$(command -v wasm32posix-ar)"
        "-DCMAKE_RANLIB=$(command -v wasm32posix-ranlib)"
    )
}

# Cross-build the WebAssembly backend of LLVM as guest libraries in
# <llvm-build>. <llvm-source> is a tree from kandelo_d_prepare_llvm_source
# and <llvm-tblgen> runs on the build machine. WASM_POSIX_SYSROOT must hold
# libc++ (kandelo_package_prepare_private_sysroot ... libcxx).
kandelo_d_build_guest_llvm() {
    local llvm_source="$1" llvm_tblgen="$2" llvm_build="$3"
    kandelo_d_cross_cmake_args
    cmake -G Ninja -S "$llvm_source/llvm" -B "$llvm_build" "${KANDELO_D_CROSS_CMAKE_ARGS[@]}" \
        "-DCMAKE_C_FLAGS=-O1 -g0 $KANDELO_D_TAIL_CALLS -include endian.h" \
        "-DCMAKE_CXX_FLAGS=-O1 -g0 $KANDELO_D_TAIL_CALLS -fno-exceptions -fno-rtti -include endian.h" \
        -DCMAKE_FIND_ROOT_PATH_MODE_PROGRAM=NEVER -DCMAKE_FIND_ROOT_PATH_MODE_LIBRARY=ONLY \
        -DCMAKE_FIND_ROOT_PATH_MODE_INCLUDE=ONLY -DLLVM_TARGETS_TO_BUILD=WebAssembly \
        "-DLLVM_TABLEGEN=$llvm_tblgen" \
        -DLLVM_HOST_TRIPLE=wasm32-unknown-kandelo-musl \
        -DLLVM_DEFAULT_TARGET_TRIPLE=wasm32-unknown-kandelo-musl \
        -DLLVM_INCLUDE_TESTS=OFF -DLLVM_INCLUDE_BENCHMARKS=OFF \
        -DLLVM_INCLUDE_EXAMPLES=OFF -DLLVM_INCLUDE_UTILS=OFF \
        -DLLVM_ENABLE_ZLIB=OFF -DLLVM_ENABLE_ZSTD=OFF -DLLVM_ENABLE_LIBXML2=OFF \
        -DLLVM_ENABLE_TERMINFO=OFF -DLLVM_ENABLE_LIBEDIT=OFF -DLLVM_ENABLE_BACKTRACES=OFF \
        -DLLVM_ENABLE_ASSERTIONS=OFF -DLLVM_ENABLE_THREADS=ON \
        -DLLVM_ENABLE_EH=OFF -DLLVM_ENABLE_RTTI=OFF \
        -DLLVM_BUILD_LLVM_DYLIB=OFF -DLLVM_LINK_LLVM_DYLIB=OFF -DBUILD_SHARED_LIBS=OFF || return
    cmake --build "$llvm_build" --target llvm-libraries --parallel "$(kandelo_d_jobs)"
}

# Configure the guest ldc2 in <work>/ldc-build from <sdk>/release-src plus
# the guest patch, against the guest LLVM in <llvm-build>. The build-machine
# LDC compiles it, and it links the runtime archives that are in
# <sdk>/runtime-build/lib when kandelo_d_link_guest_ldc runs.
kandelo_d_configure_guest_ldc() {
    local sdk="$1" llvm_build="$2" work="$3" ldc_source runtime libraries flags
    kandelo_d_cross_cmake_args
    ldc_source="$work/ldc-source"
    cp -R "$sdk/release-src" "$ldc_source" || return
    patch --batch --fuzz=0 -p1 -d "$ldc_source" < "$KANDELO_D_DIR/ldc-$KANDELO_D_LDC_VERSION-guest.patch" || return
    runtime="$sdk/release-src/runtime"
    libraries="$sdk/runtime-build/lib"
    flags="-conf= --mtriple=wasm32-unknown-kandelo-musl --mattr=+atomics,+bulk-memory,+mutable-globals,+tail-call"
    flags+=" --wasm-enable-eh --wasm-use-legacy-eh=false -gcc=wasm32posix-cc"
    flags+=" -I='$runtime/druntime/src' -I='$runtime/phobos' -I='$sdk/ldc-build/import'"
    # -O0 at the link (after MinSizeRel's -Os) stops clang from scheduling its
    # post-link wasm-opt. That pass inlines: in ldc2 it merged about 81,000
    # functions into 37,500, and the fewer but larger frames overflowed
    # WebKit's first-tier Wasm stack again. The size optimization runs in
    # kandelo_d_prepare_guest_ldc, with inlining disabled.
    cmake -G Ninja -S "$ldc_source" -B "$work/ldc-build" "${KANDELO_D_CROSS_CMAKE_ARGS[@]}" \
        "-DCMAKE_CXX_FLAGS=$KANDELO_D_TAIL_CALLS -fno-rtti -fno-exceptions -include endian.h" \
        '-DCMAKE_EXE_LINKER_FLAGS=-Wl,--threads=1 -pthread -O0' \
        "-DLLVM_DIR=$llvm_build/lib/cmake/llvm" \
        "-DD_COMPILER=$sdk/ldc-build/bin/ldmd2" "-DD_COMPILER_FLAGS=$flags" \
        "-DD_LINKER_ARGS=$libraries/libphobos2-ldc.a;$libraries/libdruntime-ldc.a;$libraries/libkandelo-continuation.a;-lm" \
        -DLDC_BUILD_RUNTIME=OFF -DLDC_ENABLE_PLUGINS=OFF -DLDC_INSTALL_LTOPLUGIN=OFF
}

# Link, or relink, the guest ldc2 in <ldc-build> against the runtime
# archives now in the SDK's runtime-build/lib.
kandelo_d_link_guest_ldc() {
    local ldc_build="$1"
    rm -f "$ldc_build/bin/ldc2.wasm"
    cmake --build "$ldc_build" --target ldc2 --parallel "$(kandelo_d_jobs)"
}

# Make the linked <ldc-build>/bin/ldc2.wasm runnable in a guest at
# <output>: run the fork instrumenter and stamp the ABI contract. With
# `optimize` (the default), also optimize for size without inlining, for
# the stack depth reason in kandelo_d_configure_guest_ldc. <scratch> holds
# the intermediate module.
kandelo_d_prepare_guest_ldc() {
    local ldc_build="$1" output="$2" scratch="$3" mode="${4:-optimize}"
    # ldc2 has no fork path once LLVM spawns its tools and DRuntime has no
    # fork-based marking, so the instrumenter leaves it unchanged and skips
    # its own wasm-opt.
    "$KANDELO_D_REPO_ROOT/scripts/run-wasm-fork-instrument.sh" "$ldc_build/bin/ldc2.wasm" \
        -o "$scratch/ldc2.instrumented.wasm" || return
    if [[ "$mode" == optimize ]]; then
        # [RUNTIME-WORKAROUND: BINARYEN-133-CONSTRAINT-ANALYSIS] -Os schedules
        # Binaryen 133's constraint-analysis pass, which aborts on some LLVM 23 code
        # and measured no worthwhile win; Kandelo skips it everywhere until a
        # re-measured decision (docs/future-improvements.md) says otherwise.
        wasm-opt "$scratch/ldc2.instrumented.wasm" --no-inline='*' -Os \
            --skip-pass=constraint-analysis --strip-debug --strip-producers \
            -o "$output" || return
        rm -f "$scratch/ldc2.instrumented.wasm"
    else
        mv "$scratch/ldc2.instrumented.wasm" "$output" || return
    fi
    kandelo_d_prepare_abi_stamp || return
    abi_contract_stamp "$output" || return
    chmod 0755 "$output"
}

# Stage the rest of the /usr tree at <stage> around the guest ldc2 at
# <stage>/bin/ldc2: its ldc2.conf, libexec/kandelo-d-link, the D imports
# under include/d, and the runtime archives from <sdk>/runtime-build/lib
# under lib/d. <scratch> holds intermediate files.
kandelo_d_stage_guest_tree() {
    local sdk="$1" stage="$2" scratch="$3" runtime digest
    runtime="$sdk/release-src/runtime"
    mkdir -p "$stage"/{bin,libexec,lib/d,include/d} || return
    install -m 0644 "$KANDELO_D_DIR/ldc2.conf" "$stage/bin/ldc2.conf" || return
    "$KANDELO_D_DIR/build-program.sh" "$sdk" "$stage/libexec/kandelo-d-link" "$KANDELO_D_DIR/guest-link.d" || return
    chmod 0755 "$stage/libexec/kandelo-d-link" || return
    cp -R "$runtime/druntime/src" "$stage/include/d/druntime" || return
    cp -R "$runtime/phobos" "$stage/include/d/phobos" || return
    cp -R "$sdk/ldc-build/import" "$stage/include/d/ldc" || return
    install -m 0644 "$sdk/runtime-build/lib/"{libphobos2-ldc,libdruntime-ldc,libkandelo-continuation}.a \
        "$stage/lib/d/" || return

    # kandelo-d-link links this object into every program the guest ldc2
    # builds, so each records the program ABI contract this tree was built
    # for.
    kandelo_d_prepare_abi_stamp || return
    digest="$("$KANDELO_ABI_STAMP_XTASK" abi-program-digest "$KANDELO_D_REPO_ROOT/abi/snapshot.json")" || return
    python3 - "$digest" "$scratch/kandelo-abi.s" <<'PY' || return
from pathlib import Path
import sys

digest = bytes.fromhex(sys.argv[1])
if len(digest) != 32:
    raise SystemExit("invalid Kandelo program ABI digest")
data = ",".join(str(value) for value in digest)
Path(sys.argv[2]).write_text('.section .custom_section.kandelo.abi.contract,"",@\n.byte ' + data + '\n')
PY
    wasm32posix-cc -c "$scratch/kandelo-abi.s" -o "$stage/lib/d/kandelo-abi.o"
}

# Build the guest LLVM and ldc2 and stage the /usr tree at <work>/usr with
# the runtime archives already in <sdk>. This is the development path
# (build-guest.sh). The package recipe runs the same steps, but rebuilds
# DRuntime and Phobos inside Kandelo and relinks ldc2 before staging.
kandelo_d_build_guest_tree() {
    local sdk="$1" llvm_source="$2" llvm_tblgen="$3" work="$4"
    kandelo_d_build_guest_llvm "$llvm_source" "$llvm_tblgen" "$work/llvm-build" || return
    kandelo_d_configure_guest_ldc "$sdk" "$work/llvm-build" "$work" || return
    kandelo_d_link_guest_ldc "$work/ldc-build" || return
    mkdir -p "$work/usr/bin" || return
    kandelo_d_prepare_guest_ldc "$work/ldc-build" "$work/usr/bin/ldc2" "$work" optimize || return
    kandelo_d_stage_guest_tree "$sdk" "$work/usr" "$work"
}

# Build the guest DUB at <output> from a verified DUB source tree.
kandelo_d_build_dub() {
    local sdk="$1" pristine="$2" output="$3" libcurl="$4" openssl="$5" zlib="$6"
    local source symbol status=0
    local -a curl_api exports
    source="$(mktemp -d "$(dirname "$output")/.kandelo-dub.XXXXXXXX")" || return
    (
        cp -R "$pristine/." "$source/" || exit
        chmod -R u+w "$source" || exit
        cd "$source" || exit
        # The Kandelo D SDK has no Fiber yet; DUB reads SDLang recipes through one.
        # The patch header explains the fallback and when to drop it.
        patch --batch --fuzz=0 -p1 < "$KANDELO_D_DIR/dub-$KANDELO_D_DUB_VERSION-sdlang-without-fiber.patch" || exit
        # DUB's upstream build.d normally writes this module from GITVER.
        printf 'module dub.version_;\nenum dubVersion = "%s";\n' "$KANDELO_D_DUB_VERSION" > source/dub/version_.d
        # Phobos binds these libcurl functions through dlsym on the executable.
        # Export the API it reads without exposing unrelated archive symbols.
        curl_api=(
            global_init global_cleanup version_info easy_init easy_setopt easy_perform
            easy_getinfo easy_duphandle easy_strerror easy_pause easy_cleanup slist_append slist_free_all
        )
        exports=()
        for symbol in "${curl_api[@]}"; do
            exports+=("-L--export=curl_$symbol")
        done
        "$KANDELO_D_DIR/build-program.sh" "$sdk" "$output" \
            -d-version=DubUseCurl -d-version=DubApplication -I=source -L-ldl \
            "${exports[@]}" @build-files.txt "$libcurl/lib/libcurl.a" \
            "$openssl/lib/libssl.a" "$openssl/lib/libcrypto.a" "$zlib/lib/libz.a"
    ) || status=$?
    rm -rf "$source"
    [[ "$status" == 0 ]] || return "$status"
    chmod 0755 "$output"
}

# Generate DUB's manual pages into <output> with upstream's
# scripts/man/gen_man.d, built for the build machine by <bootstrap>.
# gen_man.d stamps the current date unless DIFFABLE=1, which stamps the
# fixed date 2018-01-01 instead; the page header and copyright line then
# take the release date given as <date> (YYYY-MM-DD).
kandelo_d_build_dub_man_pages() {
    local bootstrap="$1" pristine="$2" output="$3" date="$4" source status=0
    source="$(mktemp -d "$(dirname "$output")/.kandelo-dub-man.XXXXXXXX")" || return
    (
        set -e
        cp -R "$pristine/." "$source/"
        chmod -R u+w "$source"
        printf 'module dub.version_;\nenum dubVersion = "%s";\n' "$KANDELO_D_DUB_VERSION" > "$source/source/dub/version_.d"
        "$bootstrap" -version=DubUseCurl -i "-I$source/source" "-of=$source/gen_man" \
            "$source/scripts/man/gen_man.d"
        (cd "$source" && DIFFABLE=1 ./gen_man)
        mkdir -p "$output"
        for page in "$source/scripts/man/"*.1; do
            if [[ "$(grep -c -e '^\.TH .* "2018-01-01" ' -e '^Copyright (c) 1999-2018 ' "$page")" != 2 ]]; then
                printf 'Unexpected DUB manual page header or copyright line in %s\n' "$page" >&2
                exit 1
            fi
            sed -e "s/^\(\.TH .*\) \"2018-01-01\" /\1 \"$date\" /" \
                -e "s/^Copyright (c) 1999-2018 /Copyright (c) 1999-${date%%-*} /" \
                "$page" > "$output/$(basename "$page")"
        done
    ) || status=$?
    rm -rf "$source"
    return "$status"
}
