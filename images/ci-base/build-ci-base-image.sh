#!/usr/bin/env bash
#
# Build the Kandelo CI base image (images/ci-base/Dockerfile) and load it
# into the local Docker daemon.
#
# Usage: images/ci-base/build-ci-base-image.sh [--platform P] [--tag T] [--guest DIR]
#
#   --platform  linux/amd64 (GitHub's runners) or linux/arm64; default: the
#               Docker server's own
#   --tag       default kandelo-ci-base:local
#   --guest     a prepared guest directory to reuse; default: prepare one in
#               local-binaries/ci-base/guest
#
# The guest is architecture-independent, so one prepared guest serves every
# platform:
#   1. Build the partial shell through the normal resolver: the shell with
#      the developer SDK, git, curl, Ruby and what Homebrew needs to build
#      formulae (`./run.sh partial shell ...`).
#   2. Compose the guest root with the Rust image builder: ci-base.kandelo-manifest
#      laid over the partial shell for what the shell doesn't carry (dash as
#      /bin/sh, skopeo, Homebrew's /etc/homebrew/brew.env, /.dockerenv,
#      /usr/local owned by the guest user), with every lazy file the shell
#      inherits made resident from the partial build's program view
#      (`--materialize-lazy`, which checks each file's SHA-256).
#      `vfs-image check-ci-base-guest` checks the result and lists the guest
#      programs; the kernel comes from the resolver.
#   3. `docker buildx build` from the repository root, with the prepared
#      guest as the `guest` build context.
#
# WHY bash: a thin entry point that runs the repository's own tools and the
# Docker CLI, which is a host tool the dev shell does not carry.
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
cd "$REPO_ROOT"

# The guest's packages besides the shell's base (the rootfs closure: bash,
# coreutils, grep, sed, gawk, findutils, diffutils, make, patch, file, ...).
# Each is resolved into the image when it is built; none stays lazy.
GUEST_PACKAGES=(
  kandelo-sdk-browser-bundle clang wasm-fork-instrument  # the developer SDK
  gcc-aliases                                            # gcc as clang, as on macOS
  rust-coverage-tools                                    # llvm-profdata, for profile-guided builds
  git curl ruby-browser-bundle perl-browser-bundle       # Homebrew itself
  tar gzip bzip2 xz                                      # bottles and sources
  unzip                                                  # brew pr-pull's CI artifacts
  # Formula builds. Without gettext: autoreconf runs autopoint when it finds
  # one, and formulae that want it name Homebrew's gettext.
  autoconf autoconf-archive automake libtool pkgconf texinfo
  which                                                  # setup-homebrew
)

platform=""
tag="kandelo-ci-base:local"
guest=""
while [ "$#" -gt 0 ]; do
  case "$1" in
    --platform) platform="${2:?--platform needs a value}"; shift 2 ;;
    --tag) tag="${2:?--tag needs a value}"; shift 2 ;;
    --guest) guest="${2:?--guest needs a value}"; shift 2 ;;
    -h|--help) sed -n '2,13p' "$0"; exit 0 ;;
    *) echo "build-ci-base-image: unknown argument $1" >&2; exit 2 ;;
  esac
done
if [ -z "$platform" ]; then
  platform="linux/$(docker version --format '{{.Server.Arch}}')"
fi

if [ -z "$guest" ]; then
  guest="$REPO_ROOT/local-binaries/ci-base/guest"
  bash run.sh partial shell "${GUEST_PACKAGES[@]}"
  rm -rf "$guest"
  mkdir -p "$guest"
  # shellcheck disable=SC2016 # expanded by the dev shell's bash
  bash scripts/dev-shell.sh bash -c '
    set -euo pipefail
    xtask=(cargo run --locked --quiet -p xtask --target "$(rustc -vV | sed -n "s/^host: //p")" --)
    dash="$("${xtask[@]}" build-deps resolve dash)"
    skopeo="$("${xtask[@]}" build-deps resolve skopeo)"
    kernel="$("${xtask[@]}" build-deps resolve kernel)"
    "${xtask[@]}" vfs-image build "images/ci-base/ci-base.kandelo-manifest#*" images/rootfs \
      --base local-binaries/partial/shell-partial.kandelo-disk \
      --materialize-lazy local-binaries/source-only-v1 \
      --artifact "dash=$dash/dash.wasm" \
      --artifact "skopeo=$skopeo/skopeo.wasm" \
      --artifact "skopeo-policy=$skopeo/containers/policy.json" \
      --artifact "skopeo-registries=$skopeo/containers/registries.d/default.yaml" \
      -o "$1/rootfs.kandelo-disk"
    "${xtask[@]}" vfs-image check-ci-base-guest "$1/rootfs.kandelo-disk" \
      --programs "$1/guest-programs.txt"
    cp "$kernel/kandelo-kernel.wasm" "$1/kernel.wasm"
  ' compose "$guest"
fi
for file in rootfs.kandelo-disk kernel.wasm guest-programs.txt; do
  [ -s "$guest/$file" ] || { echo "build-ci-base-image: $guest/$file is missing" >&2; exit 1; }
done

# The Dockerfile bundles the host, whose constants are generated from Rust.
node host/scripts/ensure-bindings.mjs

docker buildx build \
  --platform "$platform" \
  --file images/ci-base/Dockerfile \
  --build-context "guest=$guest" \
  --tag "$tag" \
  --load \
  .
echo "build-ci-base-image: built $tag for $platform"
