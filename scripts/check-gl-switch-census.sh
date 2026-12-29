#!/usr/bin/env bash
# The Rust GPU switch census (docs/plans/2026-12-06-rust-gpu-slice8-plan.md,
# K0 and "Census"): nothing in the tree names the deleted old GL stack
# except the records that must keep it.
#
# Each pattern below names part of the deleted stack. A tracked file that
# matches one fails the check unless it is in ALLOWED, each with the reason
# it keeps the name. Searches list file names only (git grep -l) and skip
# libc/glue: the old C stubs and their header are a clean room that is never
# read, and the stubs themselves are deleted.
#
#   scripts/check-gl-switch-census.sh        # exit 1 and list the matches
set -euo pipefail
repo_root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$repo_root"

# name<TAB>extended regex
patterns=(
  $'webgl-bridge\thost/src/webgl'
  $'host-gl-imports\thost_gl_'
  $'c-stubs\tgl_abi\\.h|libegl_stub|libglesv2_stub|build-gles-stubs'
  $'stub-private-egl\twpkEgl[A-Z]'
  $'display-opt-in\tkms-gl-scanout|"kgpu-display"|\\bgpuDisplay\\b|\\bkgpuDisplay\\b|KGPU_ACTIVITY_NEEDS_DISPLAY_MACHINE|OLD_STACK_ACTIVITY_ON_DISPLAY_MACHINE'
  $'presenters\tkms-bitmap-(display|recovery|relay)|dri/cursor-plane|dri/kms-gamma'
  $'kgpu-v1\tkandelo\\.kgpu\\.v1|\\bKGPU_V1\\b|\\bkgpu_v1\\b'
  $'kandelo-gl-package\tkandelo-gl-sysroot|kandelo_package_use_kandelo_gl|kandelo-gl@'
  $'legacy-cts\tgraphics-cts-kgpu|graphics-cts-egl|--stack (legacy|kgpu)'
)

# Paths (exact, or a directory prefix ending in /) that keep a name, and why.
allowed=(
  # This plan's records and the agents' working notes.
  "docs/plans/"
  ".superpowers/"
  "scripts/check-gl-switch-census.sh"
  # K2: the frozen ABI-56 records keep emitting the same snapshot sections.
  "abi/snapshot.json"
  "crates/shared/src/lib.rs"
  "crates/program-abi/src/lib.rs"
  "tools/xtask/src/dump_abi.rs"
  # K0: history entries of the ABI record and dated measurement records.
  "docs/abi-versioning.md"
  "docs/measurements/"
  # Retirement notes: request 604 answers ENOSYS and admission refuses
  # kandelo.kgpu.v1 by name.
  "crates/kandelo-gl/src/kgpu.rs"
  "crates/kernel/src/lib.rs"
  "crates/program-abi/src/program_extensions.rs"
  "crates/shared/src/kgpu.rs"
  # The frozen pre-switch program's provenance.
  "host/test/fixtures/frozen/README.md"
  # Refusals by name: retired image features, and the import check that
  # rejects old-stack and kgpu v1 imports.
  "web-libs/kandelo-session/src/demo-config.ts"
  "web-libs/kandelo-session/test/demo-config.test.ts"
  "tests/package-system/source-rootfs-shell-bridge.test.ts"
  "scripts/check-kgpu-gl-imports.py"
  "host/node/test/kgpu-boundary.test.ts"
  "host/node/test/kgpu-gl-link.test.ts"
  # The runner's usage error for the retired --stack switch.
  "host/node/test/graphics-cts-guest.test.ts"
)

# Retired runtime-workaround entries keep their history (K0).
while IFS= read -r entry; do
  allowed+=("$(dirname "$entry")/")
done < <(git grep -l '^status = "retired"' -- 'tests/runtime-workarounds/*/entry.toml')

is_allowed() {
  local path="$1" entry
  for entry in "${allowed[@]}"; do
    if [[ "$entry" == */ ]]; then
      [[ "$path" == "$entry"* ]] && return 0
    else
      [[ "$path" == "$entry" ]] && return 0
    fi
  done
  return 1
}

failures=0
for pattern in "${patterns[@]}"; do
  name="${pattern%%$'\t'*}" regex="${pattern#*$'\t'}"
  while IFS= read -r path; do
    [[ -n "$path" ]] || continue
    is_allowed "$path" && continue
    echo "census: $name: $path"
    failures=$((failures + 1))
  done < <(git grep -l -E -e "$regex" -- . ':!libc/glue' || true)
done
if (( failures > 0 )); then
  echo "census: $failures path(s) still name the deleted GL stack" >&2
  exit 1
fi
echo "census: clean"
