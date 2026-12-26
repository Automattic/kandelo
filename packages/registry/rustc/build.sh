#!/usr/bin/env bash
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
repo="$(cd "$here/../../.." && pwd)"
source "$repo/scripts/package-build-roots.sh"
kandelo_package_load_source_metadata "$here"
kandelo_package_prepare_build_roots "$here" wasm32
work="$KANDELO_PACKAGE_WORK_DIR"
src="$work/rust-source"
libcxx="${WASM_POSIX_DEP_LIBCXX_DIR:?missing declared libcxx dependency}"
: "${WASM_POSIX_DEP_RUST_LLVM_DIR:?missing declared rust-llvm dependency}"
source "$repo/sdk/activate.sh"
# rustc's internal APIs and the standard-library metadata require the exact
# compiler revision used to build this source tree, not merely its version.
commit=09a4ad6b65feb4e363c5625faf96a1e53db026b5
test "$(rustc -vV | sed -n 's/^commit-hash: //p')" = "$commit" || {
  echo "rustc guest bootstrap requires the repository's pinned compiler ($commit)" >&2
  exit 1
}
kandelo_package_stage_primary_source rustc "$src" "$work"
for patch_file in "$here"/source-patches/*.patch; do
  patch --fuzz=0 -p1 -d "$src" < "$patch_file"
done
# Use the exact compiler libraries for all tools, without a host rustc-dev
# sysroot or optional upstream workspace submodules.
python3 "$here/prepare-tools.py" "$src"
export WASM_POSIX_DEP_WORK_DIR="$work" WASM_POSIX_DEP_LIBCXX_DIR="$libcxx"
export WASM_POSIX_SYSROOT
WASM_POSIX_SYSROOT="$(kandelo_package_prepare_private_sysroot rustc "$repo/sysroot" libcxx)"
# Guest programs get the ordinary Kandelo std, which keeps fork for commands
# posix_spawn cannot express. Build it before the compiler's Cargo config
# exists, which would redirect its dependencies to the compiler's vendor tree.
(
  source "$repo/scripts/package-rust-build-env.sh"
  kandelo_package_rust_guest_env "$repo" "$work"
  KANDELO_RUST_DIR="$work/guest-std" bash "$repo/scripts/build-rust-sysroot.sh"
)
(
  source "$repo/scripts/package-rust-build-env.sh"
  # The compilers launch the linker and doctests with posix_spawn only, so
  # they carry no fork call to instrument (sdk/rust/std-kandelo.patch,
  # "Process spawning"). rust-llvm likewise has no fork fallback.
  #
  # Optimize the linked compilers for size. They are compiled at opt-level 1,
  # which would optimize them for little else, and they are large downloads.
  export CARGO_ENCODED_RUSTFLAGS=$'--cfg=kandelo_spawn_only\x1f-Clink-arg=-Os'
  kandelo_package_rust_build_env "$repo" "$src" "$work" "$here/patches"
  export CFG_VERSION='1.102.0-nightly (09a4ad6b6 2026-12-16)'
  export CFG_RELEASE=1.102.0-nightly CFG_RELEASE_CHANNEL=nightly
  export DOC_RUST_LANG_ORG_CHANNEL=nightly
  export CFG_VER_HASH="$commit" CFG_VER_DATE=2026-12-16
  export CFG_COMPILER_HOST_TRIPLE=wasm32-unknown-kandelo-std
  export CFG_DEFAULT_CODEGEN_BACKEND=llvm CFG_LIBDIR_RELATIVE=lib RUSTC_INSTALL_BINDIR=bin
  export RUSTC_BOOTSTRAP=1
  export CC_wasm32_unknown_kandelo_std="$(command -v wasm32posix-cc)"
  export CXX_wasm32_unknown_kandelo_std="$(command -v wasm32posix-c++)"
  export AR_wasm32_unknown_kandelo_std="$(command -v wasm32posix-ar)"
  case "$(rustc -vV | sed -n 's/^host: //p')" in
    *-apple-darwin) export REAL_LIBRARY_PATH_VAR=DYLD_LIBRARY_PATH ;;
    *) export REAL_LIBRARY_PATH_VAR=LD_LIBRARY_PATH ;;
  esac
  export LLVM_CONFIG="$here/llvm-config.py" LLVM_USE_LIBCXX=1
  export LLVM_STATIC_STDCPP="$libcxx/lib/libc++.a"
  export LLVM_LINKER_FLAGS="-L$libcxx/lib -lc++abi"
  export CARGO_PROFILE_RELEASE_OPT_LEVEL=1 CARGO_PROFILE_RELEASE_DEBUG=0
  export CARGO_PROFILE_RELEASE_LTO=false CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16
  cd "$src"
  cargo build --locked --release -j 3 \
    -p rustc-main -p rustdoc-tool -p rustfmt-nightly -p clippy \
    --features rustc-main/llvm \
    --bin rustc-main --bin rustdoc-tool-binary --bin rustfmt \
    --bin cargo-fmt --bin cargo-clippy --bin clippy-driver \
    --target wasm32-unknown-kandelo-std --target-dir "$work/target"
)
export WASM_POSIX_INSTALL_LOCAL_MIRROR=0
export WASM_POSIX_INSTALL_FORK_INSTRUMENTATION=auto
source "$repo/scripts/install-local-binary.sh"
source "$repo/scripts/wasm-artifact-guards.sh"
for tool in rustc rustdoc rustfmt cargo-fmt cargo-clippy clippy-driver; do
  binary="$tool"
  case "$tool" in
    rustc) binary=rustc-main ;;
    rustdoc) binary=rustdoc-tool-binary ;;
  esac
  output="$work/target/wasm32-unknown-kandelo-std/release/$binary.wasm"
  # The tools are built without fork (see above), so they install unchanged
  # and keep their function names. A fork import would make the fork
  # instrumentation keep nearly every compiler function resumable again.
  if wasm_imports_kernel_fork "$output"; then
    echo "rustc: $tool imports kernel.kernel_fork; shortest call chain from main:" >&2
    "$repo/scripts/run-wasm-fork-instrument.sh" "$output" --sink-report --no-sinks \
      --explain main | grep '^W' >&2 || true
    exit 1
  fi
  install_local_binary rustc "$output" "$tool.wasm"
done
# Ship the matching prebuilt std separately; projects do not need rust-src.
python3.14 - "$work/guest-std/sysroot/lib/rustlib/wasm32-unknown-kandelo-std" "$work/rust-std.zip" <<'PY'
from pathlib import Path
import sys, zipfile
root = Path(sys.argv[1])
with zipfile.ZipFile(sys.argv[2], 'w', compression=zipfile.ZIP_ZSTANDARD) as archive:
    for path in sorted(root.rglob('*')):
        if path.is_file():
            entry = zipfile.ZipInfo('lib/rustlib/' + root.name + '/' + path.relative_to(root).as_posix(), (1980, 1, 1, 0, 0, 0))
            entry.external_attr = 0o100644 << 16
            entry.compress_type = zipfile.ZIP_ZSTANDARD
            entry.compress_level = 19
            archive.writestr(entry, path.read_bytes())
PY
install_local_runtime_file rustc "$work/rust-std.zip" rust-std.zip
