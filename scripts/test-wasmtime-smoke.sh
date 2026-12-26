#!/usr/bin/env bash
set -euo pipefail

repo_root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$repo_root"

if [ -z "${KANDELO_DEV_SHELL_TOOL_PATH:-}" ]; then
    exec bash scripts/dev-shell.sh bash "$repo_root/scripts/test-wasmtime-smoke.sh" "$@"
fi

if [ "$#" -ne 1 ]; then
    echo "Usage: $0 <freshly built wasm32 kernel.wasm>" >&2
    exit 2
fi

work="$(mktemp -d "${TMPDIR:-/tmp}/kandelo-wasmtime-smoke.XXXXXX")"
trap 'rm -rf -- "$work/shared" "$work/saved" "$work/older"; rm -- "$work/probe-outside" "$work/guest.wasm" "$work/threads.wasm" "$work/rootfs.kandelo-disk" "$work/stdout" "$work/stderr" 2>/dev/null || true; rmdir -- "$work"' EXIT
kernel="$1"
host_target="$(rustc -vV | sed -n 's/^host: //p')"
wasm32posix-cc -O2 crates/host-native/smoke.c -o "$work/guest.wasm"
wasm32posix-cc -O2 programs/thread-limit.c --kandelo-thread-slots 2 -o "$work/threads.wasm"
cargo build --locked -p host-native --target "$host_target"
runner="${CARGO_TARGET_DIR:-target}/$host_target/debug/host-native"
"$runner" image "$work/rootfs.kandelo-disk"
"$runner" run "$1" "$work/rootfs.kandelo-disk" "$work/guest.wasm"
status=0
"$runner" exec "$1" "$work/rootfs.kandelo-disk" "$work/guest.wasm" \
    --env 'KANDELO_BUILD_TEST=guest environment' -- build-guest 'arg with spaces' \
    > "$work/stdout" 2> "$work/stderr" || status=$?
if [ "$status" -ne 7 ] || [ "$(cat "$work/stdout")" != 'arg with spaces' ] || \
    [ "$(cat "$work/stderr")" != 'guest environment' ]; then
    echo "Wasmtime build guest returned unexpected output or exit status $status" >&2
    cat "$work/stdout" "$work/stderr" >&2
    exit 1
fi
echo "Wasmtime build guest preserved arguments, environment, output streams and exit status"
status=0
"$runner" exec "$1" "$work/rootfs.kandelo-disk" "$work/guest.wasm" -- terminate-guest || status=$?
if [ "$status" -ne 143 ]; then
    echo "Wasmtime build guest did not report SIGTERM (status $status)" >&2
    exit 1
fi
echo "Wasmtime build guest reported the kernel's signal exit status"
"$runner" exec "$1" "$work/rootfs.kandelo-disk" "$work/threads.wasm" -- thread-limit > "$work/stdout"
if [ "$(cat "$work/stdout")" != THREAD_LIMIT_PASS ]; then
    echo "Wasmtime threaded guest returned unexpected output" >&2
    cat "$work/stdout" >&2
    exit 1
fi
echo "Wasmtime threaded guest started, joined and ran out of threads"
digest="$(shasum -a 256 "$work/rootfs.kandelo-disk" | cut -d ' ' -f 1)"
other="$(printf x | shasum -a 256 | cut -d ' ' -f 1)"
status=0
"$runner" exec "$1" "$work/rootfs.kandelo-disk" "$work/guest.wasm" --image-sha256 "$digest" -- terminate-guest || status=$?
if [ "$status" -ne 143 ] || "$runner" exec "$1" "$work/rootfs.kandelo-disk" "$work/guest.wasm" \
    --image-sha256 "$other" -- terminate-guest 2> "$work/stderr" || ! grep -q 'the image is damaged' "$work/stderr"; then
    echo "Wasmtime did not check the image's digest correctly (status $status)" >&2
    exit 1
fi
echo "Wasmtime kernel checked the image's digest"
mkdir "$work/shared"
deferred() {
    status=0
    "$runner" exec "$kernel" "$work/rootfs.kandelo-disk" "$work/guest.wasm" \
        --deferred-files "$work/shared" --break-first-try -- deferred-guest \
        > "$work/stdout" 2> "$work/stderr" || status=$?
}
echo 'not in the image' > "$work/shared/deferred.txt"
deferred
if [ "$status" -ne 0 ] || [ "$(cat "$work/stdout")" != 'not in the image' ]; then
    echo "Wasmtime guest could not read a file the image only names (status $status)" >&2
    cat "$work/stderr" >&2
    exit 1
fi
echo 'some other text!' > "$work/shared/deferred.txt"
deferred
if [ "$status" -ne 41 ] || ! grep -q 'not those the image names' "$work/stderr"; then
    echo "Wasmtime guest read bytes the image does not name (status $status)" >&2
    exit 1
fi
rm "$work/shared/deferred.txt"
echo "Wasmtime kernel tried again for a deferred file, and refused wrong bytes"
echo host > "$work/shared/from-host"
echo outside > "$work/probe-outside"
ln -s ../probe-outside "$work/shared/escape"
status=0
"$runner" exec "$1" "$work/rootfs.kandelo-disk" "$work/guest.wasm" \
    --mount "/shared=$work/shared" -- directory-guest || status=$?
if [ "$status" -ne 0 ] || [ "$(cat "$work/shared/from-host")" != $'host\nguest' ] || \
    [ "$(cat "$work/shared/renamed")" != 0123 ] || [ "$(cat "$work/probe-outside")" != outside ] || \
    [ "$(cd "$work/shared" && echo *)" != 'deep escape from-host renamed' ]; then
    echo "Wasmtime guest did not use the mounted directory correctly (status $status)" >&2
    ls -lR "$work/shared" >&2
    exit 1
fi
echo "Wasmtime guest read and wrote a directory of this machine"
mkdir "$work/saved"
expected='kandelo'
for round in one two three four; do
    compact=()
    if [ "$round" = two ]; then compact=(--compact); fi
    status=0
    "$runner" exec "$kernel" "$work/rootfs.kandelo-disk" "$work/guest.wasm" \
        --saved-computer "$work/saved" ${compact[@]+"${compact[@]}"} -- saved-guest "$round" \
        > "$work/stdout" || status=$?
    slot=g1
    if [ "$round" = one ]; then slot=g0; fi
    if [ "$status" -ne 0 ] || [ "$(cat "$work/stdout")" != "$expected" ] || \
        { [ "$round" != two ] && [ ! -f "$work/saved/$slot.volume" ]; } || \
        [ "$(cd "$work/saved" && echo *.volume | wc -w)" -ne 1 ]; then
        echo "Wasmtime saved computer was not right in round $round (status $status)" >&2
        cat "$work/stdout" >&2
        ls -l "$work/saved" >&2
        exit 1
    fi
    expected="$expected"$'\n'"$round"
done
echo "Wasmtime guest found its changes on the saved computer, also after it was compacted"
mkdir "$work/older"
expected='kandelo'
for step in 'one --older-journal' 'two --older-journal --compact' 'three --upgrade' 'four'; do
    read -r round options <<< "$step"
    status=0
    # shellcheck disable=SC2086 # options are words
    "$runner" exec "$kernel" "$work/rootfs.kandelo-disk" "$work/guest.wasm" \
        --saved-computer "$work/older" $options -- saved-guest "$round" > "$work/stdout" || status=$?
    case "$round" in
        one) files='journal' ;;
        two) files='g0.journal' ;;
        *) files='*.volume' ;;
    esac
    # shellcheck disable=SC2086 # files is a pattern
    if [ "$status" -ne 0 ] || [ "$(cat "$work/stdout")" != "$expected" ] || \
        ! (cd "$work/older" && ls $files) > /dev/null || \
        { [ "$round" = four ] && ls "$work/older" | grep -q journal; }; then
        echo "Wasmtime older saved computer was not right in round $round (status $status)" >&2
        cat "$work/stdout" >&2
        ls -l "$work/older" >&2
        exit 1
    fi
    expected="$expected"$'\n'"$round"
done
echo "Wasmtime guest found its changes in an older journal, and on the disk made of it"
