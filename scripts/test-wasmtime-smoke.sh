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
trap 'rm -rf -- "$work/compiled" "$work/shared" "$work/special" "$work/saved" "$work/older" "$work/saved-busy"; rm -- "$work/server-output" "$work/busy-stderr" "$work/session" "$work/probe-outside" "$work/guest.wasm" "$work/threads.wasm" "$work/mappings.wasm" "$work/blocked.wasm" "$work/spawn.wasm" "$work/fork.wasm" "$work/shared-files.wasm" "$work/special-files.wasm" "$work/wasi-calls.wasm" "$work/wasi-parent.wasm" "$work/crash.wasm" "$work/rootfs.kandelo-disk" "$work/spawn.kandelo-disk" "$work/stdout" "$work/stderr" 2>/dev/null || true; rmdir -- "$work"' EXIT
kernel="$1"
host_target="$(rustc -vV | sed -n 's/^host: //p')"
# Puts the DRM headers in the sysroot, which a rebuilt libc does not have.
bash scripts/build-dri-stubs.sh
wasm32-kandelo-cc -O2 crates/host-wasmtime/smoke.c -o "$work/guest.wasm"
wasm32-kandelo-cc -O2 programs/thread-limit.c --kandelo-thread-slots 2 -o "$work/threads.wasm"
wasm32-kandelo-cc -O2 host/test/fixtures/mapping-memory.c -o "$work/mappings.wasm"
wasm32-kandelo-cc -O2 host/test/fixtures/blocked-calls.c -o "$work/blocked.wasm"
scripts/run-wasm-fork-instrument.sh "$work/blocked.wasm" -o "$work/blocked.wasm"
wasm32-kandelo-cc -O2 crates/host-wasmtime/spawn.c -o "$work/spawn.wasm"
wasm32-kandelo-cc -O2 crates/host-wasmtime/fork.c -o "$work/fork.wasm"
scripts/run-wasm-fork-instrument.sh "$work/fork.wasm" -o "$work/fork.wasm"
wasm32-kandelo-cc -O2 host/test/fixtures/shared-files.c -o "$work/shared-files.wasm"
wasm32-kandelo-cc -O2 host/test/fixtures/host-special-files.c -o "$work/special-files.wasm"
scripts/run-wasm-fork-instrument.sh "$work/shared-files.wasm" -o "$work/shared-files.wasm"
wasm32-kandelo-cc -O2 host/test/fixtures/crash-each-way.c -o "$work/crash.wasm"
scripts/run-wasm-fork-instrument.sh "$work/crash.wasm" -o "$work/crash.wasm"
host/test/support/compile-wasi-fixture.sh host/test/fixtures/wasi-calls.c "$work/wasi-calls.wasm"
wasm32-kandelo-cc -O2 host/test/fixtures/wasi-parent.c -o "$work/wasi-parent.wasm"
# The runner compiles the kernel for the first program below and keeps the
# result for the others. Without optimization that takes it about ten times as
# long. Its debug assertions stay on.
mkdir "$work/compiled"
export KANDELO_COMPILED_KERNELS="$work/compiled"
CARGO_PROFILE_DEV_OPT_LEVEL=2 cargo build --locked -p host-wasmtime --target "$host_target"
runner="${CARGO_TARGET_DIR:-target}/$host_target/debug/host-wasmtime"
"$runner" image "$work/rootfs.kandelo-disk"
"$runner" run "$1" "$work/rootfs.kandelo-disk" "$work/guest.wasm"
# The runner waits a minute for a thread that never leaves, so this one runs
# beside the others.
mkdir "$work/saved-busy"
"$runner" exec "$1" "$work/rootfs.kandelo-disk" "$work/guest.wasm" --saved-computer "$work/saved-busy" -- \
    saved-busy-guest busy > /dev/null 2> "$work/busy-stderr" &
busy=$!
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
status=0
"$runner" exec "$1" "$work/rootfs.kandelo-disk" "$work/guest.wasm" --memory-pages 16 -- build-guest x \
    2> "$work/stderr" || status=$?
if [ "$status" -ne 1 ] || ! grep -q 'no memory for the program (errno 12)' "$work/stderr"; then
    echo "Wasmtime started a program that the computer has no memory for (status $status)" >&2
    cat "$work/stderr" >&2
    exit 1
fi
echo "Wasmtime refused a program that the computer has no memory for"
"$runner" exec "$1" "$work/rootfs.kandelo-disk" "$work/mappings.wasm" -- mapping-memory > "$work/stdout"
if [ "$(cat "$work/stdout")" != MAPPING_MEMORY_PASS ]; then
    echo "Wasmtime guest found something wrong with the memory of its mappings" >&2
    cat "$work/stdout" >&2
    exit 1
fi
echo "Wasmtime guest mapped, moved, grew and reused memory"
"$runner" exec "$1" "$work/rootfs.kandelo-disk" "$work/wasi-calls.wasm" -- wasi-calls > "$work/stdout" || true
if [ "$(cat "$work/stdout")" != PASS ]; then
    echo "Wasmtime WASI guest found something wrong" >&2
    cat "$work/stdout" >&2
    exit 1
fi
"$runner" image "$work/spawn.kandelo-disk" "$work/wasi-calls.wasm"
status=0
"$runner" exec "$1" "$work/spawn.kandelo-disk" "$work/wasi-parent.wasm" -- wasi-parent /program > "$work/stdout" || status=$?
rm "$work/spawn.kandelo-disk"
if [ "$(cat "$work/stdout")" != PASS ] || [ "$status" -ne 23 ]; then
    echo "Wasmtime WASI guest could not use what another program gave it (status $status)" >&2
    cat "$work/stdout" >&2
    exit 1
fi
echo "Wasmtime WASI guest made every call"
waits_in() {
    "$runner" exec "$1" "$work/rootfs.kandelo-disk" "$work/blocked.wasm" -- blocked-calls "${@:2}" \
        > "$work/stdout" || true
    if [ "$(tail -n 1 "$work/stdout")" != PASS ]; then
        echo "Wasmtime guest did not go on after a call that had to wait" >&2
        cat "$work/stdout" >&2
        exit 1
    fi
}
# All but networks and caught signals, which this host does not have.
waits_in "$1" transfer-unix transfer-sendto transfer-readv transfer-writev transfer-stream transfer-eventfd \
    transfer-timerfd transfer-signalfd transfer-terminal transfer-timeout transfer-cancel transfer-stopped
waits_in "$1" long-pipe long-descriptors long-timeout long-stopped long-nonblocking
waits_in "$1" copy queue-received queue-sent queue-timeout sysv semaphore
waits_in "$1" poll-pipe poll-hangup poll-room poll-eventfd poll-timerfd poll-terminal poll-shutdown poll-timeout \
    poll-epoll poll-added poll-cancel epoll ppoll-ready select pselect-ready
waits_in "$1" open timer-repeats timer-alarm timer-overrun timer-absolute timer-silent timer-ends sound-ends random-bytes
echo "Wasmtime guest waited in calls on pipes, sockets, events, timers, a terminal, queues and semaphores"
"$runner" image "$work/spawn.kandelo-disk" "$work/spawn.wasm"
# Enough memory for its programs at once, but not if one that never started keeps
# what it had.
"$runner" exec "$1" "$work/spawn.kandelo-disk" "$work/spawn.wasm" --memory-pages 1024 -- spawn > "$work/stdout"
if [ "$(cat "$work/stdout")" != spawned ]; then
    echo "Wasmtime guest could not spawn other programs" >&2
    cat "$work/stdout" >&2
    exit 1
fi
echo "Wasmtime guest spawned programs and waited for them"
"$runner" image "$work/spawn.kandelo-disk" "$work/fork.wasm"
"$runner" exec "$1" "$work/spawn.kandelo-disk" "$work/fork.wasm" -- fork > "$work/stdout"
if [ "$(cat "$work/stdout")" != FORK_PASS ]; then
    echo "Wasmtime guest could not fork" >&2
    cat "$work/stdout" >&2
    exit 1
fi
echo "Wasmtime guest forked, vforked, and stopped a child and let it go on"
"$runner" exec "$1" "$work/spawn.kandelo-disk" "$work/crash.wasm" -- crash > "$work/stdout" 2> "$work/stderr" || true
for where in main thread; do
    printf "$where, %s: signal %s\n" 'bad pointer' 11 'unaligned atomic' 11 'stack overflow' 11 'divide by zero' 8 \
        'smallest integer / -1' 8 'NaN to integer' 8 trap 4
done | if ! diff - "$work/stdout"; then
    echo "Wasmtime did not end crashed guests by their signals" >&2
    cat "$work/stderr" >&2
    exit 1
fi
echo "Wasmtime guest crashed in every way, and only the program that did ended"
"$runner" exec "$1" "$work/rootfs.kandelo-disk" "$work/guest.wasm" --paste 'pasted text' -- clipboard-guest > "$work/stdout"
if [ "$(cat "$work/stdout")" != 'pasted text' ]; then
    echo "Wasmtime guest did not receive the pasted text" >&2
    cat "$work/stdout" >&2
    exit 1
fi
echo "Wasmtime guest took pasted text and the host heard that it did"
"$runner" exec "$1" "$work/rootfs.kandelo-disk" "$work/guest.wasm" --write '/note=written ' --print /note --key KeyA -- \
    input-guest /dev/input/event0 > "$work/stdout"
"$runner" exec "$1" "$work/rootfs.kandelo-disk" "$work/guest.wasm" --click 639,0 -- \
    input-guest /dev/input/event1 >> "$work/stdout"
if [ "$(cat "$work/stdout")" != 'written 1:30:1 1:30:0 3:0:65535 1:272:1 1:272:0 ' ]; then
    echo "Wasmtime guest did not read the key press and the click, or its host not write a file" >&2
    cat "$work/stdout" >&2
    exit 1
fi
echo "Wasmtime host wrote a file, and the guest read a key press and a click"
status=0
"$runner" exec "$1" "$work/rootfs.kandelo-disk" "$work/guest.wasm" --signal 100,15 -- \
    input-guest /dev/input/event0 || status=$?
if [ "$status" -ne 143 ]; then
    echo "Wasmtime guest did not end by its host's signal (status $status)" >&2
    exit 1
fi
echo "Wasmtime guest ended by a signal of its host"
"$runner" exec "$1" "$work/rootfs.kandelo-disk" "$work/guest.wasm" --input '100,what the host gave' -- \
    stdin-guest > "$work/stdout"
if [ "$(cat "$work/stdout")" != 'what the host gave' ]; then
    echo "Wasmtime guest did not read its standard input to the end" >&2
    cat "$work/stdout" >&2
    exit 1
fi
echo "Wasmtime guest read what its host gave it, and the end"
"$runner" exec "$1" "$work/rootfs.kandelo-disk" "$work/guest.wasm" -- sound-guest
echo "Wasmtime guest played sound in real time"
"$runner" exec "$1" "$work/rootfs.kandelo-disk" "$work/guest.wasm" -- flip-guest
echo "Wasmtime guest flipped a display at its refresh rate"
mkfifo "$work/server-output"
"$runner" exec "$1" "$work/rootfs.kandelo-disk" "$work/guest.wasm" --session-host "$work/session" -- \
    session-server > "$work/server-output" &
server=$!
exec 3< "$work/server-output"
read -r line <&3
status=0
"$runner" exec "$1" "$work/rootfs.kandelo-disk" "$work/guest.wasm" --session-join "$work/session" -- \
    session-client || status=$?
server_status=0
wait "$server" || server_status=$?
exec 3<&-
if [ "$line" != listening ] || [ "$status" -ne 0 ] || [ "$server_status" -ne 0 ]; then
    echo "Wasmtime computers could not talk to each other (server $server_status, client $status)" >&2
    exit 1
fi
echo "Wasmtime programs on two computers found each other by name and connected"
digest="$(shasum -a 256 "$work/rootfs.kandelo-disk" | cut -d ' ' -f 1)"
other="$(printf x | shasum -a 256 | cut -d ' ' -f 1)"
status=0
"$runner" exec "$1" "$work/rootfs.kandelo-disk" "$work/guest.wasm" --image-sha256 "$digest" -- terminate-guest || status=$?
if [ "$status" -ne 143 ] || "$runner" exec "$1" "$work/rootfs.kandelo-disk" "$work/guest.wasm" \
    --image-sha256 "$other" -- terminate-guest 2> "$work/stderr" || ! grep -q 'image is damaged' "$work/stderr"; then
    echo "Wasmtime did not check the image's digest correctly (status $status)" >&2
    exit 1
fi
echo "Wasmtime kernel checked the image's digest"
mkdir "$work/shared"
deferred() {
    status=0
    "$runner" exec "$kernel" "$work/rootfs.kandelo-disk" "$work/guest.wasm" \
        --deferred-files "$work/shared" --break-first-try "$@" -- deferred-guest \
        > "$work/stdout" 2> "$work/stderr" || status=$?
}
echo 'not in the image' > "$work/shared/deferred.txt"
deferred --print /deferred
if [ "$status" -ne 0 ] || [ "$(uniq -c "$work/stdout" | tr -s ' ')" != ' 2 not in the image' ]; then
    echo "Wasmtime guest and its host could not both read a file the image only names (status $status)" >&2
    cat "$work/stderr" >&2
    exit 1
fi
echo 'some other text!' > "$work/shared/deferred.txt"
deferred
if [ "$status" -ne 41 ] || ! grep -q 'not those the image names' "$work/stderr"; then
    echo "Wasmtime guest read bytes the image does not name (status $status)" >&2
    cat "$work/stderr" >&2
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
echo "Wasmtime guest read and wrote a directory of the host system"
mkdir "$work/special"
mkfifo "$work/special/pipe"
"$runner" exec "$1" "$work/rootfs.kandelo-disk" "$work/special-files.wasm" \
    --mount "/special=$work/special" -- host-special-files /special > "$work/stdout" || true
if [ "$(cat "$work/stdout")" != refused ]; then
    echo "Wasmtime guest was not refused a named pipe of this machine: $(cat "$work/stdout")" >&2
    exit 1
fi
echo "Wasmtime guest was refused a named pipe of this machine"
rm "$work/spawn.kandelo-disk"
"$runner" image "$work/spawn.kandelo-disk" "$work/shared-files.wasm"
mkdir "$work/shared/mapped"
for directory in /shared/mapped /tmp; do
    "$runner" exec "$1" "$work/spawn.kandelo-disk" "$work/shared-files.wasm" \
        --mount "/shared=$work/shared" -- shared-files "$directory" /program > "$work/stdout" || true
    if [ "$(cat "$work/stdout")" != SHARED_FILES_PASS ]; then
        echo "Wasmtime guest found something wrong with the files it shares in $directory" >&2
        cat "$work/stdout" >&2
        exit 1
    fi
done
if [ "$(cat "$work/shared/mapped/"{kept,exited,execed})" != pPcCmaindonedone ]; then
    echo "Wasmtime guest did not write what it shared to the files of the host system" >&2
    exit 1
fi
echo "Wasmtime guest shared files with its children, also those of the host system"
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
if wait "$busy" || ! grep -q 'did not unwind' "$work/busy-stderr"; then
    echo "Wasmtime ended a thread that computes; this test needs another way to end a run early" >&2
    cat "$work/busy-stderr" >&2
    exit 1
fi
"$runner" exec "$kernel" "$work/rootfs.kandelo-disk" "$work/guest.wasm" \
    --saved-computer "$work/saved-busy" -- saved-guest next > "$work/stdout"
if [ "$(cat "$work/stdout")" != $'kandelo\nbusy' ]; then
    echo "Wasmtime lost the changes of a guest that left a thread behind" >&2
    cat "$work/stdout" >&2
    exit 1
fi
echo "Wasmtime saved what a guest changed although one of its threads never ended"
mkdir "$work/older"
echo "somebody's work" > "$work/older/journal"
status=0
"$runner" exec "$kernel" "$work/rootfs.kandelo-disk" "$work/guest.wasm" \
    --saved-computer "$work/older" -- saved-guest one > "$work/stdout" 2> "$work/stderr" || status=$?
if [ "$status" -eq 0 ] || ! grep -q 'in a format that this version no longer opens' "$work/stderr" || \
    [ "$(cat "$work/older/journal")" != "somebody's work" ]; then
    echo "Wasmtime did not refuse a computer from before KIFS v3 (status $status)" >&2
    cat "$work/stderr" >&2
    ls -l "$work/older" >&2
    exit 1
fi
echo "Wasmtime refused a computer from before KIFS v3 and left its files alone"
