#!/usr/bin/env bash
# Shared by Go package recipes. Source this file after
# scripts/package-build-roots.sh; do not execute it directly.
#
# WHY shell: package recipes are Bash and source shared shell helpers
# (package-build-roots.sh, kandelo-go-bootstrap.sh). These functions
# sequence upstream Go's and golang.org/x/sys's own build and generator
# scripts (make.bash, mkall.sh) and edit a staged source tree.
#
# A Go package builds with the Kandelo Go SDK in three steps:
#
#   kandelo_go_prepare_toolchain   build the patched Go host tools
#   kandelo_go_port_x_sys <src>    generate the SDK's golang.org/x/sys
#                                  port and substitute it for the copy
#                                  the package vendors
#   kandelo_go_port_x_term <src>   the same for golang.org/x/term
#
# The substitutions are recorded as go.mod replacements, so a binary's
# build information names the SDK's port (`=> ./_kandelo/golang.org/x/sys`).
# Each port is written for one upstream release (sdk/go/x-sys/upstream.env,
# sdk/go/x-term/upstream.env). A package that vendors another release
# fails here; update the port rather than mixing releases.

kandelo_go_repo_root() {
    cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P
}

# Build the patched Go toolchain from the recipe's `upstream_go` Git input
# and export the environment wasm32posix-go reads.
kandelo_go_prepare_toolchain() {
    local repo work toolchain upstream
    repo="$(kandelo_go_repo_root)" || return
    work="${KANDELO_PACKAGE_WORK_DIR:?prepare the package build roots first}"
    : "${WASM_POSIX_BUILD_GIT_UPSTREAM_GO_DIR:?declare the upstream_go Git input in build.toml}"
    upstream="${WASM_POSIX_BUILD_GIT_UPSTREAM_GO_COMMIT:?missing resolved upstream Go revision}"
    toolchain="$work/go"
    # shellcheck source=scripts/kandelo-go-bootstrap.sh
    source "$repo/scripts/kandelo-go-bootstrap.sh"
    if [ -d "$toolchain" ]; then
        kandelo_package_remove_private_tree "$toolchain" || return
    fi
    git clone --quiet --shared --no-checkout "$WASM_POSIX_BUILD_GIT_UPSTREAM_GO_DIR" "$toolchain" || return
    git -C "$toolchain" checkout --quiet --detach "$upstream" || return
    kandelo_go_patch_sources "$toolchain" "$repo/sdk/go/patches" || return
    kandelo_go_build_host_tools "$toolchain" "$work" "$upstream" || return
    mkdir -p "$work/gocache" "$work/tmp" || return
    export KANDELO_GO_ROOT="$toolchain" GOCACHE="$work/gocache" GOTMPDIR="$work/tmp"
    export GOPROXY=off GOSUMDB=off GOWORK=off GOTOOLCHAIN=local GOENV=off
}

# Read NAME's upstream.env: the module path, version and commit its port
# applies to.
kandelo_go_port_pin() {
    local name="$1" repo env
    repo="$(kandelo_go_repo_root)" || return
    env="$repo/sdk/go/$name/upstream.env"
    KANDELO_GO_PORT_MODULE="" KANDELO_GO_PORT_VERSION="" KANDELO_GO_PORT_COMMIT=""
    # shellcheck source=/dev/null
    source "$env" || return
    : "${KANDELO_GO_PORT_MODULE:?$env names no module}"
    : "${KANDELO_GO_PORT_VERSION:?$env names no version}"
    : "${KANDELO_GO_PORT_COMMIT:?$env names no commit}"
}

# Fail unless the package vendors exactly the release the port applies to.
kandelo_go_require_vendored_release() {
    local src="$1" module="$2" version="$3" modules="$1/vendor/modules.txt" listed
    [ -f "$modules" ] || {
        echo "ERROR: $src has no vendor/modules.txt; Go packages build from their vendored modules" >&2
        return 2
    }
    listed="$(awk -v m="$module" '$1 == "#" && $2 == m { print $3; exit }' "$modules")" || return
    if [ -z "$listed" ]; then
        echo "ERROR: $src does not vendor $module" >&2
        return 2
    fi
    if [ "$listed" != "$version" ]; then
        echo "ERROR: $src vendors $module $listed, but the Kandelo port is for $version." >&2
        echo "       Port $module $listed in sdk/go before building this package." >&2
        return 2
    fi
}

# Replace the vendored copy of MODULE with the module tree at PORT, and
# record the replacement in go.mod and vendor/modules.txt.
kandelo_go_substitute_module() {
    local src="$1" module="$2" version="$3" port="$4"
    local modules="$src/vendor/modules.txt" target pkg rel file
    target="$src/_kandelo/$module"
    if grep -Eq "^replace[[:space:]]+$module([[:space:]]|$)" "$src/go.mod" \
        || grep -Eq "^[[:space:]]+$module[[:space:]].*=>" "$src/go.mod"; then
        echo "ERROR: $src/go.mod already replaces $module" >&2
        return 2
    fi
    mkdir -p "$(dirname "$target")" || return
    cp -R "$port" "$target" || return
    rm -rf "$target/.git" || return
    [ -f "$target/go.mod" ] || printf 'module %s\n' "$module" > "$target/go.mod" || return

    # Refresh every package directory modules.txt lists for the module.
    while IFS= read -r pkg; do
        rel="${pkg#"$module"}"
        rel="${rel#/}"
        [ -d "$target/$rel" ] || {
            echo "ERROR: the Kandelo port of $module has no package $pkg" >&2
            return 2
        }
        find "$src/vendor/$pkg" -maxdepth 1 -type f -delete || return
        for file in "$target/$rel"/*; do
            [ -f "$file" ] || continue
            case "$file" in
                *_test.go) continue ;;
            esac
            cp "$file" "$src/vendor/$pkg/" || return
        done
    done < <(awk -v m="$module" '
        $1 == "#" { inmod = ($2 == m); next }
        inmod && $0 !~ /^#/ { print }
    ' "$modules")

    printf '\nreplace %s %s => ./_kandelo/%s\n' "$module" "$version" "$module" >> "$src/go.mod" || return
    awk -v m="$module" -v v="$version" '
        $1 == "#" && $2 == m && $3 == v && NF == 3 { print $0 " => ./_kandelo/" m; next }
        { print }
    ' "$modules" > "$modules.kandelo" || return
    mv "$modules.kandelo" "$modules"
}

# Generate the SDK's golang.org/x/sys port for kandelo/wasm32 and
# substitute it into SRC. The recipe declares the `x_sys` Git input at
# the commit in sdk/go/x-sys/upstream.env, depends on the kernel, and
# lists cargo:host-native among its inputs: mkerrors.sh runs a C program
# for its error and signal strings, and it runs in a Kandelo kernel.
kandelo_go_port_x_sys() {
    local src="$1" repo work xsys patch runner kernel image
    repo="$(kandelo_go_repo_root)" || return
    work="${KANDELO_PACKAGE_WORK_DIR:?prepare the package build roots first}"
    : "${KANDELO_GO_ROOT:?run kandelo_go_prepare_toolchain first}"
    : "${WASM_POSIX_BUILD_GIT_X_SYS_DIR:?declare the x_sys Git input in build.toml}"
    kandelo_go_port_pin x-sys || return
    if [ "${WASM_POSIX_BUILD_GIT_X_SYS_COMMIT:-}" != "$KANDELO_GO_PORT_COMMIT" ]; then
        echo "ERROR: build.toml's x_sys input is ${WASM_POSIX_BUILD_GIT_X_SYS_COMMIT:-unset};" \
            "sdk/go/x-sys is for $KANDELO_GO_PORT_COMMIT" >&2
        return 2
    fi
    kandelo_go_require_vendored_release "$src" "$KANDELO_GO_PORT_MODULE" "$KANDELO_GO_PORT_VERSION" || return

    xsys="$work/x-sys"
    if [ -d "$xsys" ]; then
        kandelo_package_remove_private_tree "$xsys" || return
    fi
    git clone --quiet --shared --no-checkout "$WASM_POSIX_BUILD_GIT_X_SYS_DIR" "$xsys" || return
    git -C "$xsys" checkout --quiet --detach "$KANDELO_GO_PORT_COMMIT" || return
    for patch in "$repo"/sdk/go/x-sys/patches/*.patch; do
        git -C "$xsys" apply --whitespace=error-all -- "$patch" || return
    done

    kernel="${WASM_POSIX_DEP_KERNEL_DIR:?declare the kernel dependency}/kandelo-kernel.wasm"
    runner="${WASM_POSIX_NATIVE_HELP_RUNNER:?declare cargo:host-native in build.toml inputs}"
    [ -f "$kernel" ] || { echo "ERROR: missing kernel $kernel" >&2; return 2; }
    [ -x "$runner" ] || { echo "ERROR: host-native runner is not executable: $runner" >&2; return 2; }
    image="$work/x-sys-gorun.kandelo-disk"
    "$runner" image "$image" >/dev/null || return
    # mkerrors.sh runs "$GORUN ./_errors": run that program in Kandelo.
    printf '#!/usr/bin/env bash\nset -e\nprogram="$1"; shift\nexec %q exec %q %q "$program" -- "$(basename "$program")" "$@"\n' \
        "$runner" "$kernel" "$image" > "$work/x-sys-gorun" || return
    chmod +x "$work/x-sys-gorun" || return

    (
        set -e
        cd "$xsys/unix"
        # The generators run on the build machine with Kandelo's Go
        # toolchain (whose cgo reads Wasm debug information) and C compiler.
        export PATH="$KANDELO_GO_ROOT/bin:$PATH"
        export GOROOT="$KANDELO_GO_ROOT" GOOS=kandelo GOARCH=wasm32
        export CGO_ENABLED=1 CC=wasm32posix-cc GORUN="$work/x-sys-gorun"
        # mkall.sh runs its commands with `sh` and ignores their failures.
        # Run each command it prints under errexit and pipefail instead.
        ./mkall.sh -n > "$work/x-sys-mkall.txt"
        while IFS= read -r command; do
            echo "==> x/sys: $command" >&2
            bash -euo pipefail -c "$command"
        done < "$work/x-sys-mkall.txt"
        rm -rf _obj
        CGO_ENABLED=0 go build ./
    ) || return

    kandelo_go_substitute_module "$src" "$KANDELO_GO_PORT_MODULE" "$KANDELO_GO_PORT_VERSION" "$xsys" || return
}

# Patch the vendored golang.org/x/term with the SDK's port and substitute
# the result as a module replacement, as for x/sys.
kandelo_go_port_x_term() {
    local src="$1" repo work port patch
    repo="$(kandelo_go_repo_root)" || return
    work="${KANDELO_PACKAGE_WORK_DIR:?prepare the package build roots first}"
    kandelo_go_port_pin x-term || return
    kandelo_go_require_vendored_release "$src" "$KANDELO_GO_PORT_MODULE" "$KANDELO_GO_PORT_VERSION" || return
    port="$work/x-term"
    if [ -d "$port" ]; then
        kandelo_package_remove_private_tree "$port" || return
    fi
    mkdir -p "$port" || return
    cp -R "$src/vendor/$KANDELO_GO_PORT_MODULE/." "$port/" || return
    for patch in "$repo"/sdk/go/x-term/patches/*.patch; do
        kandelo_package_git_apply_patch "$port" "$patch" || return
    done
    kandelo_go_substitute_module "$src" "$KANDELO_GO_PORT_MODULE" "$KANDELO_GO_PORT_VERSION" "$port" || return
}
