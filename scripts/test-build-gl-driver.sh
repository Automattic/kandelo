#!/usr/bin/env bash
# The GL driver's sysroot layer (scripts/build-gl-driver.sh) rebuilds when,
# and only when, its own inputs change. A fixture checkout runs the real
# script, stamp helper and pkg-config writer; the driver recipe and the two
# Rust tools it calls are stand-ins, so nothing is compiled.
set -euo pipefail
REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd -P)"
test_root="$(mktemp -d)"
test_root="$(cd "$test_root" && pwd -P)"
trap 'rm -rf "$test_root"' EXIT
fail() { echo "test-build-gl-driver: $*" >&2; exit 1; }

repo="$test_root/repo"
fake_bin="$test_root/bin"
mkdir -p "$repo/scripts" "$repo/crates/kandelo-gl" "$repo/sdk/rust" "$repo/sysroot/lib" "$fake_bin"
for script in build-gl-driver.sh build-step-input-hash.sh write-graphics-pkgconfig.sh; do
    cp "$REPO_ROOT/scripts/$script" "$repo/scripts/$script"
done
for header in EGL/egl.h GLES2/gl2ext.h GLES3/gl3.h; do
    mkdir -p "$repo/libc/musl-overlay/include/$(dirname "$header")"
    printf 'header %s\n' "$header" > "$repo/libc/musl-overlay/include/$header"
done
printf 'target spec\n' > "$repo/sdk/rust/wasm32-unknown-kandelo.json"
printf 'closure one\n' > "$repo/closure"
printf 'archive one\n' > "$repo/archive"

# The recipe: counts its runs and installs the fixture archive. It can embed
# the checkout path, or change an input mid-build, on request.
cat > "$repo/crates/kandelo-gl/build-archive.sh" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
repo="$(cd "$(dirname "$0")/../.." && pwd)"
: "${CARGO_TARGET_DIR:?the installer must name a Cargo target directory}"
[ "$1" = --out ] || exit 2
printf 'build\n' >> "$repo/builds"
cp "$repo/archive" "$2"
if [ -n "${FIXTURE_EMBED_CHECKOUT:-}" ]; then printf '%s\n' "$repo" >> "$2"; fi
if [ -n "${FIXTURE_CHANGE_INPUT:-}" ]; then printf 'changed mid-build\n' > "$repo/closure"; fi
EOF
# xtask's closure key is the fixture file's content. A caller's Rust flags
# must not reach it.
cat > "$fake_bin/cargo" <<'EOF'
#!/usr/bin/env bash
[ -z "${RUSTFLAGS:-}" ] || { echo "fixture cargo: RUSTFLAGS leaked into the key" >&2; exit 1; }
case " $* " in *" workspace-closure-sha --crates kandelo-gl --recipe crates/kandelo-gl/build-archive.sh "*) ;;
    *) echo "fixture cargo: unexpected arguments: $*" >&2; exit 1 ;; esac
printf 'cargo\n' >> cargo-runs
# Stand-ins for the ways xtask can end without a key. A process killed by a
# signal prints nothing itself.
case "${FIXTURE_XTASK:-}" in
    error) echo "fixture xtask: the real reason" >&2; exit 7 ;;
    killed) kill -KILL $$ ;;
    silent) exit 0 ;;
esac
cat closure
EOF
printf '#!/bin/sh\necho "host: fixture-host"\n' > "$fake_bin/rustc"
chmod +x "$fake_bin/cargo" "$fake_bin/rustc"

# The ambient environment must not choose the xtask: a case that wants a
# prepared one names it.
unset WASM_POSIX_XTASK_BIN
run() { env PATH="$fake_bin:$PATH" bash "$repo/scripts/build-gl-driver.sh" "$@"; }
builds() { if [ -f "$repo/builds" ]; then wc -l < "$repo/builds" | tr -d ' '; else echo 0; fi; }
expect_builds() { [ "$(builds)" = "$1" ] || fail "$2: expected $1 builds, saw $(builds)"; }
lib="$repo/sysroot/lib"

run >/dev/null
expect_builds 1 'a sysroot without the layer'
cmp -s "$lib/libEGL.a" "$repo/archive" || fail 'libEGL.a is not the recipe output'
cmp -s "$lib/libGLESv2.a" "$lib/libEGL.a" || fail 'libGLESv2.a is not the same archive'
grep -q -- '-lEGL' "$lib/pkgconfig/egl.pc" || fail 'egl.pc is missing'
grep -q -- '-lGLESv2' "$lib/pkgconfig/glesv2.pc" || fail 'glesv2.pc is missing'
[ -s "$repo/sysroot/.kandelo-gl.input-hash" ] || fail 'no stamp'
[ -z "$(find "$lib" -name '.kandelo-gl.*')" ] || fail 'the staging directory was left behind'

run | grep -q 'up to date' || fail 'a current layer did not report itself current'
expect_builds 1 'an unchanged checkout'
RUSTFLAGS=-Cfixture run >/dev/null
expect_builds 1 "a caller's RUSTFLAGS"

printf 'closure two\n' > "$repo/closure"
run >/dev/null
expect_builds 2 'a changed driver closure'
printf 'header gained a function\n' >> "$repo/libc/musl-overlay/include/GLES3/gl3.h"
run >/dev/null
expect_builds 3 'a changed Khronos header'
rm "$lib/libGLESv2.a"
run >/dev/null
expect_builds 4 'a missing libGLESv2.a'
[ -f "$lib/libGLESv2.a" ] || fail 'libGLESv2.a was not reinstalled'
KANDELO_BOOTSTRAP_FORCE_REBUILD=1 run >/dev/null
expect_builds 5 'a forced rebuild'

# A failed build leaves the installed archive alone and the layer stale.
installed="$(cat "$lib/libEGL.a")"
printf 'archive two\n' > "$repo/archive"
printf 'closure three\n' > "$repo/closure"
if FIXTURE_EMBED_CHECKOUT=1 run >"$test_root/embed.log" 2>&1; then
    fail 'an archive naming the checkout was installed'
fi
grep -q 'embeds the checkout path' "$test_root/embed.log" || fail 'the checkout-path failure was not reported'
[ "$(cat "$lib/libEGL.a")" = "$installed" ] || fail 'a rejected archive replaced libEGL.a'
if FIXTURE_CHANGE_INPUT=1 run >"$test_root/race.log" 2>&1; then
    fail 'a build whose inputs changed mid-build was installed'
fi
grep -q 'inputs changed during the build' "$test_root/race.log" || fail 'the mid-build change was not reported'
[ "$(cat "$lib/libEGL.a")" = "$installed" ] || fail 'a stale build replaced libEGL.a'
run >/dev/null
cmp -s "$lib/libEGL.a" "$repo/archive" || fail 'the layer did not recover after failed builds'

# A key step that fails reports how it ended, builds nothing, and leaves the
# installed layer alone.
before="$(builds)"
expect_key_failure() {
    local mode="$1" expected="$2" log="$test_root/key-$1.log"
    if FIXTURE_XTASK="$mode" run >"$log" 2>&1; then fail "xtask $mode: the installer succeeded"; fi
    grep -qF "$expected" "$log" || { cat "$log" >&2; fail "xtask $mode: expected '$expected'"; }
    expect_builds "$before" "xtask $mode"
}
expect_key_failure error 'fixture xtask: the real reason'
expect_key_failure error 'kandelo-gl closure key failed with exit status 7'
expect_key_failure killed 'kandelo-gl closure key failed with exit status 137 (killed by signal 9)'
expect_key_failure silent 'xtask succeeded but printed no kandelo-gl closure key'

# A prepared xtask computes the key without running Cargo, which replaces the
# shared xtask binary under every other caller that is starting it.
cat > "$test_root/prepared-xtask" <<'EOF'
#!/usr/bin/env bash
[ -z "${RUSTFLAGS:-}" ] || { echo "prepared xtask: RUSTFLAGS leaked into the key" >&2; exit 1; }
[ "$*" = "workspace-closure-sha --crates kandelo-gl --recipe crates/kandelo-gl/build-archive.sh" ] ||
    { echo "prepared xtask: unexpected arguments: $*" >&2; exit 1; }
cat closure
EOF
chmod +x "$test_root/prepared-xtask"
rm "$repo/cargo-runs"
RUSTFLAGS=-Cfixture WASM_POSIX_XTASK_BIN="$test_root/prepared-xtask" run | grep -q 'up to date' ||
    fail 'a prepared xtask computed a different key'
printf 'closure four\n' > "$repo/closure"
WASM_POSIX_XTASK_BIN="$test_root/prepared-xtask" run >/dev/null
expect_builds "$((before + 1))" 'a changed closure with a prepared xtask'
[ ! -e "$repo/cargo-runs" ] || fail 'the key step ran Cargo although an xtask was prepared'
if WASM_POSIX_XTASK_BIN="$test_root/absent" run >"$test_root/absent.log" 2>&1; then
    fail 'a missing prepared xtask was ignored'
fi
grep -q 'exit status 127' "$test_root/absent.log" || fail 'a missing prepared xtask was not reported'
[ ! -e "$repo/cargo-runs" ] || fail 'a missing prepared xtask fell back to Cargo'

# The driver is wasm32 only.
run --arch wasm64posix
[ ! -e "$repo/sysroot64" ] || fail 'wasm64 got a GL layer'
echo 'test-build-gl-driver: ok'
