# shellcheck shell=bash
# Run a package build command inside a Kandelo machine.
#
# Source this from a recipe, then call:
#
#   kandelo_guest_build --workspace <dir> [--input <guest>=<host>]...
#       [--env K=V]... [--timeout-ms <n>] [--delegate-sdk-tools] -- <argv...>
#
# The machine boots the declared kernel and an image dependency, so the
# recipe's package.toml must list the kernel and one image:
#
#   depends_on = ["kernel@0.1.0", "kandelo-build-image@0.1.0", ...]
#
# The build image carries the guest compiler toolchain, for a build that
# compiles inside Kandelo. A step that only runs programs it already has
# needs no compiler, and can declare the base rootfs instead:
#
#   depends_on = ["kernel@0.1.0", "rootfs@0.1.0", ...]
#
# The workspace is mounted read-write at /build and must live under
# WASM_POSIX_DEP_WORK_DIR. Inputs are mounted read-only. Guest output is
# streamed to stderr and kept in $WASM_POSIX_DEP_WORK_DIR/guest-build.log.
# Returns the guest command's exit status (124 when it timed out).
#
# Files the guest creates on the workspace mount reach the host as mode 0600;
# set modes on the host when installing outputs.
#
# --delegate-sdk-tools runs the guest's compiler, linker and archiver as this
# checkout's native SDK driver whenever every path they use is on the
# workspace or an input; they produce the same bytes either way. The native
# tools act with the host user's permissions on those directories. See
# docs/sdk-guide.md, "Running SDK tools natively".
#
# See docs/package-management.md, "Building inside Kandelo".

kandelo_guest_build() {
    local repo_root
    repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

    local kernel_dir="${WASM_POSIX_DEP_KERNEL_DIR:-}"
    local work_dir="${WASM_POSIX_DEP_WORK_DIR:-}"
    local image=""
    if [ -n "${WASM_POSIX_DEP_KANDELO_BUILD_IMAGE_DIR:-}" ]; then
        image="$WASM_POSIX_DEP_KANDELO_BUILD_IMAGE_DIR/kandelo-build-image.kandelo-disk"
    elif [ -n "${WASM_POSIX_DEP_ROOTFS_DIR:-}" ]; then
        image="$WASM_POSIX_DEP_ROOTFS_DIR/rootfs.kandelo-disk"
    fi
    if [ -z "$kernel_dir" ] || [ -z "$image" ] || [ -z "$work_dir" ]; then
        echo "kandelo_guest_build: needs the kernel and an image dependency" \
            "(kandelo-build-image or rootfs) and a resolver work dir" \
            "(WASM_POSIX_DEP_KERNEL_DIR, WASM_POSIX_DEP_KANDELO_BUILD_IMAGE_DIR" \
            "or WASM_POSIX_DEP_ROOTFS_DIR, WASM_POSIX_DEP_WORK_DIR)" >&2
        return 2
    fi
    local kernel="$kernel_dir/kandelo-kernel.wasm"
    [ -f "$kernel" ] || { echo "kandelo_guest_build: $kernel not found" >&2; return 2; }
    [ -f "$image" ] || { echo "kandelo_guest_build: $image not found" >&2; return 2; }
    if [ -z "${SOURCE_DATE_EPOCH:-}" ]; then
        echo "kandelo_guest_build: SOURCE_DATE_EPOCH must be set (run under scripts/dev-shell.sh)" >&2
        return 2
    fi

    # One hour unless the recipe says otherwise: a wedged guest build must
    # fail the package build rather than hold it open forever.
    local -a args=(--timeout-ms 3600000) forwarded=()
    local timeout_given=0 delegate=0 in_command=0
    for arg in "$@"; do
        if [ "$in_command" -eq 0 ] && [ "$arg" = "--delegate-sdk-tools" ]; then
            delegate=1
            continue
        fi
        if [ "$in_command" -eq 0 ]; then
            [ "$arg" = "--" ] && in_command=1
            [ "$arg" = "--timeout-ms" ] && timeout_given=1
        fi
        forwarded+=("$arg")
    done
    [ "$timeout_given" -eq 1 ] && args=()
    if [ "$delegate" -eq 1 ]; then
        # The native SDK driver is a build-machine program: build it with the
        # build machine's compiler, not the recipe's cross toolchain.
        if ! env -u CC -u CXX -u AR -u RANLIB -u NM -u LD -u CPP \
            -u CFLAGS -u CXXFLAGS -u CPPFLAGS -u LDFLAGS \
            bash "$repo_root/scripts/build-kandelo-cc.sh" --if-stale >&2; then
            echo "kandelo_guest_build: cannot build the native SDK driver" >&2
            return 2
        fi
        args+=(--delegate-sdk-tools "$repo_root/sdk/.build/bin/kandelo-cc")
    fi

    # tsx opens an IPC socket under TMPDIR; the resolver's content-hashed work
    # dir is long enough to overflow the macOS unix-socket path limit.
    local tsx_tmp status
    tsx_tmp="$(mktemp -d /tmp/kandelo-guest-build.XXXXXX)"
    # Captured with if/else so a failing build returns its status even when
    # the calling recipe runs under `set -e`.
    if TMPDIR="$tsx_tmp" node "$repo_root/node_modules/tsx/dist/cli.mjs" \
        "$repo_root/scripts/guest-build.ts" \
        --kernel "$kernel" \
        --image "$image" \
        --log "$work_dir/guest-build.log" \
        --source-date-epoch "$SOURCE_DATE_EPOCH" \
        "${args[@]}" \
        "${forwarded[@]}"; then
        status=0
    else
        status=$?
    fi
    rm -rf -- "$tsx_tmp"
    return "$status"
}
