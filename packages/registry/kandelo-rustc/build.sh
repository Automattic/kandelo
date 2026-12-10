#!/usr/bin/env bash
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
repo="$(cd "$here/../../.." && pwd)"
source "$repo/scripts/package-build-roots.sh"
kandelo_package_prepare_build_roots "$here" wasm32
work="$KANDELO_PACKAGE_WORK_DIR"
src="$work/src"
rm -rf "$src"
mkdir -p "$src/crates"
# The program is a workspace crate built natively for the build machine and
# here for Kandelo, like kandelo-cc: stage it with its path dependencies and
# the workspace lockfile.
for member in kandelo-rustc wasm-artifact program-abi; do
  cp -R "$repo/crates/$member" "$src/crates/$member"
  rm -rf "$src/crates/$member/target" "$src/crates/$member/tests"
  awk '/^\[dev-dependencies\]/ { skip = 1; next } /^\[/ { skip = 0 } !skip' \
    "$repo/crates/$member/Cargo.toml" > "$src/crates/$member/Cargo.toml"
done
cp "$repo/Cargo.lock" "$src/Cargo.lock"
# build.rs reuses xtask's canonical ABI digest calculation.
mkdir -p "$src/tools/xtask/src"
cp "$repo/tools/xtask/src/local_abi_identity.rs" "$src/tools/xtask/src/"
{
  printf '[workspace]\nresolver = "2"\nmembers = ["crates/kandelo-rustc", "crates/wasm-artifact", "crates/program-abi"]\n\n'
  sed -n '/^\[workspace.package\]/,/^$/p' "$repo/Cargo.toml"
} > "$src/Cargo.toml"
source "$repo/sdk/activate.sh"
# Bind user executables to the same program surface as the SDK's packages.
# The resolver's prepared xtask is preferred; a standalone recipe builds it
# through the ordinary host Cargo path. Pass the snapshot explicitly so a
# relocated tool never supplies another checkout's ABI identity.
if [ -n "${WASM_POSIX_XTASK_BIN:-}" ]; then
  digest=$("$WASM_POSIX_XTASK_BIN" abi-program-digest "$repo/abi/snapshot.json")
else
  host=$(rustc -vV | sed -n 's/^host: //p')
  digest=$(cd "$repo" && cargo run --locked --release --quiet -p xtask --target "$host" -- abi-program-digest "$repo/abi/snapshot.json")
fi
[[ "$digest" =~ ^[0-9a-f]{64}$ ]] || { echo "invalid SDK program ABI digest: $digest" >&2; exit 1; }
export KANDELO_GUEST_PROGRAM_ABI_DIGEST="$digest"
(
  source "$repo/scripts/package-rust-build-env.sh"
  kandelo_package_rust_build_env "$repo" "$src" "$work" "$here/patches"
  export CARGO_PROFILE_RELEASE_LTO=false
  cd "$src"
  cargo build --locked --release --target wasm32-unknown-kandelo-std --target-dir "$work/target" \
    -p kandelo-rustc --bin kandelo-rustc
)
# The SDK's crate ports, which the Cargo entry point selects for projects
# that lock registry libc or psm (src/sdk_crates.rs): the Kandelo libc this
# build's std uses, assembled by the build machine's copy of this program
# (src/sysroot.rs) from
# sdk/rust/libc-upstream and libc-kandelo.patch, and the psm ports.
ports="$work/crate-ports/share/kandelo/rust-sdk/crates"
mkdir -p "$ports/patches"
cp -R "$src/.kandelo-rust/sysroot/libc-kandelo" "$ports/libc"
cp "$repo"/sdk/rust/crate-patches/*.patch "$ports/patches/"
bash "$repo/images/vfs/scripts/create-deterministic-zip.sh" "$work/crate-ports" "$work/rust-crate-ports.zip"
export WASM_POSIX_INSTALL_LOCAL_MIRROR=0 WASM_POSIX_INSTALL_FORK_INSTRUMENTATION=auto
source "$repo/scripts/install-local-binary.sh"
install_local_binary kandelo-rustc "$work/target/wasm32-unknown-kandelo-std/release/kandelo-rustc.wasm" kandelo-rustc.wasm
install_local_runtime_file kandelo-rustc "$work/rust-crate-ports.zip" rust-crate-ports.zip
