#!/usr/bin/env bash
# Switch this checkout between the baseline and the direct-syscall package
# variant, then rebuild the kernel and rootfs set through the normal package
# path (cache hits after the first build of each variant).
#   direct:   apply direct-variant.patch (direct-entry kernel package, glue
#             import declared to the package audit) and direct-glue.patch
#             with KANDELO_DIRECT_SYSCALLS defined, in the tree.
#   baseline: restore those files from HEAD.
# Never run this while a build or test of this checkout is in progress.
set -euo pipefail
cd "$(dirname "$0")/../.."
B=benchmarks/in-thread-kernel
files=(libc/glue/channel_syscall.c packages/registry/kernel/build-kernel.sh tools/xtask/src/package_imports.rs)
git checkout HEAD -- "${files[@]}"
if [ "${1:?baseline|direct}" = direct ]; then
  git apply "$B/direct-variant.patch"
  patch -s libc/glue/channel_syscall.c < "$B/direct-glue.patch"
  sed -i.orig '1i\
#define KANDELO_DIRECT_SYSCALLS 1
' libc/glue/channel_syscall.c && rm -f libc/glue/channel_syscall.c.orig
elif [ "$1" != baseline ]; then
  echo "usage: variant.sh baseline|direct" >&2; exit 2
fi
"$B/disk-guard.sh" ./run.sh build kernel rootfs > ".scratch/variant-$1.log" 2>&1 || { tail -20 ".scratch/variant-$1.log"; exit 1; }
echo "variant $1: $(grep -o '"disposition":"[a-z]*"' ".scratch/variant-$1.log" | sort | uniq -c | tr '\n' ' ')"
