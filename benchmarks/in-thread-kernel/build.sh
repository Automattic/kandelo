#!/usr/bin/env bash
# Build everything the in-thread kernel experiments use, into
# .scratch/in-thread-kernel/. Run through scripts/dev-shell.sh.
set -euo pipefail
cd "$(dirname "$0")/../.."
OUT=.scratch/in-thread-kernel
HOST_TARGET=$(rustc -vV | sed -n 's/^host: //p')
mkdir -p "$OUT"

# 1. Benchmark Wasm modules and the bridge (from their WAT sources).
for wat in benchmarks/in-thread-kernel/wat/*.wat host/src/direct/bridge32.wat host/src/direct/trampoline.wat; do
  cargo run -q --release --manifest-path benchmarks/in-thread-kernel/sync-check/Cargo.toml \
    --bin wat2wasm --target "$HOST_TARGET" -- \
    "$wat" "$OUT/$(basename "${wat%.wat}").wasm"
done

# The host embeds the trampoline as base64; fail on drift from its source.
embedded=$(sed -n '/^const TRAMPOLINE_BASE64 =/{n;s/^ *"\([^"]*\)".*/\1/p;}' host/src/direct/direct-kernel-instance.ts)
[ "$embedded" = "$(base64 < "$OUT/trampoline.wasm" | tr -d '\n')" ] || {
  echo "TRAMPOLINE_BASE64 in direct-kernel-instance.ts is stale; set it to:" >&2
  base64 < "$OUT/trampoline.wasm" | tr -d '\n' >&2; echo >&2; exit 1; }

# 2. The direct-entry kernel.
CARGO_TARGET_DIR="$PWD/$OUT/target" cargo --config 'profile.release.package.sha2.opt-level=3' \
  build --release -p kandelo -Z build-std=core,alloc --features direct-entry
cp "$OUT/target/wasm32-unknown-unknown/release/kandelo_kernel.wasm" "$OUT/kernel-direct.wasm"

# 3. libc glue variants: direct syscalls, and control arm (a) spinning.
rm -rf "$OUT/glue-direct" "$OUT/glue-spin"
# The direct and spin paths live in direct-glue.patch, not in libc/glue,
# because every package's cache key hashes libc/glue.
# Start from the committed glue so this also works while the direct
# package variant has the patch applied in the tree.
for variant in direct spin; do
  cp -R libc/glue "$OUT/glue-$variant"
  git show HEAD:libc/glue/channel_syscall.c > "$OUT/glue-$variant/channel_syscall.c"
  patch -s "$OUT/glue-$variant/channel_syscall.c" < benchmarks/in-thread-kernel/direct-glue.patch
done
sed -i.orig '1i\
#define KANDELO_DIRECT_SYSCALLS 1
' "$OUT/glue-direct/channel_syscall.c"
sed -i.orig '1i\
#define KANDELO_CHANNEL_SPIN 20000
' "$OUT/glue-spin/channel_syscall.c"
rm -f "$OUT"/glue-*/channel_syscall.c.orig
rm -rf "$OUT/glue-channel"
cp -R libc/glue "$OUT/glue-channel"
git show HEAD:libc/glue/channel_syscall.c > "$OUT/glue-channel/channel_syscall.c"

# 4. sysbench with each glue, fork-instrumented.
for variant in channel direct spin; do
  WASM_POSIX_GLUE_DIR="$PWD/$OUT/glue-$variant" sdk/bin/wasm32posix-cc benchmarks/in-thread-kernel/sysbench.c -O2 \
    -o "$OUT/sysbench.$variant.linked.wasm"
  scripts/run-wasm-fork-instrument.sh "$OUT/sysbench.$variant.linked.wasm" -o "$OUT/sysbench.$variant.wasm"
done
# 5. The configure workload's script, generated from its autoconf input.
rm -rf "$OUT/configure-fixture"
cp -R benchmarks/in-thread-kernel/configure-fixture "$OUT/configure-fixture"
(cd "$OUT/configure-fixture" && autoconf && rm -rf autom4te.cache)

ls -la "$OUT"/*.wasm
