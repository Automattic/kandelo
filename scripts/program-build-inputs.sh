#!/usr/bin/env bash
# The inputs of scripts/build-programs.sh, folded into one digest.
#
# WHY Bash: sourced by run.sh and scripts/build-programs.sh, the shell entry
# points that build the test programs, and built on the same
# build-step-input-hash.sh primitive the rootfs and host builds use.
#
# build-programs.sh records this digest when it finishes, and run.sh's
# has_programs rebuilds when the recorded digest no longer matches: a program
# source, a fixture, the build script, the SDK or either sysroot changed.
# The sysroots carry their own input stamp (libc, its glue and the compiler;
# scripts/musl-build-state.sh), so it stands in for them here.
source "$(dirname "${BASH_SOURCE[0]}")/build-step-input-hash.sh"

PROGRAM_BUILD_INPUT_STAMP=local-binaries/programs/.kandelo-programs.input-hash

# program_build_input_hash <repo_root>
program_build_input_hash() {
    local repo="$1" path
    local inputs=()
    # Tracked and untracked sources only: these trees also hold build outputs.
    while IFS= read -r -d '' path; do
        case "$path" in
            *.wasm|*.wasm.linked|*.so|*.a|*.o) continue ;;
        esac
        inputs+=("$path")
    done < <(cd "$repo" && {
        git ls-files -z -- programs examples benchmarks/programs crates/fork-instrument
        git ls-files -z --others --exclude-standard -- programs examples benchmarks/programs
    })
    repo_input_hash "$repo" "${inputs[@]}" \
        crates/kgpu-stream/include/kandelo/kgpu_stream.h \
        host/test/fixtures/fork-memory-clone.c \
        host/test/fixtures/host-tcp-service-client.c \
        host/test/fixtures/kms-cursor.c \
        packages/registry/program-packages.json \
        third_party/Inconsolata-Regular.ttf \
        abi/snapshot.json \
        sdk/bin \
        scripts/build-programs.sh \
        scripts/build-programs-abi-stamp.sh \
        scripts/run-wasm-fork-instrument.sh \
        scripts/browser-memory64-example-fixtures.sh \
        scripts/browser-memory64-example-fixtures.txt \
        scripts/program-build-inputs.sh \
        scripts/build-step-input-hash.sh \
        "literal:sysroot=$(cat "$repo/sysroot/.kandelo-musl.input-hash" 2>/dev/null)" \
        "literal:sysroot64=$(cat "$repo/sysroot64/.kandelo-musl.input-hash" 2>/dev/null)"
}
