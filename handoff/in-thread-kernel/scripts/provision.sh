#!/bin/bash
# Provision a benchmark/test worktree with the main checkout's built inputs (APFS clones).
set -euo pipefail
M=/Users/brandon/.t3/worktrees/wasm-posix-kernel/t3-0139ae12-b7ab61ff4c211083
W="$1"; cd "$W"
[ -e node_modules ] || ln -s "$M/node_modules" node_modules
[ -e host/node_modules ] || ln -s "$M/host/node_modules" host/node_modules
[ -e sysroot ] || cp -cR "$M/sysroot" sysroot
[ -e sysroot64 ] || cp -cR "$M/sysroot64" sysroot64
for d in local-binaries binaries host/wasm benchmarks/wasm packages/registry/wordpress/wordpress packages/registry/wordpress/sqlite-database-integration; do
  rm -rf "$d"; mkdir -p "$(dirname "$d")"; cp -cR "$M/$d" "$d"
done
echo "provisioned $W"
