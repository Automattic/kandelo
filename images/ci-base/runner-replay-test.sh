#!/usr/bin/env bash
#
# Replay what GitHub's runner does with a job container against the Kandelo
# CI base image, and check what each step should see.
#
# Usage: images/ci-base/runner-replay-test.sh [--image T] [--homebrew] [--keep]
#
#   --image     default kandelo-ci-base:local
#   --homebrew  also install Homebrew into /usr/local inside the running
#               container, as install.sh does (needs the network)
#   --keep      leave the container running afterwards
#
# The runner (actions/runner, ContainerOperationProvider and StepHost):
#   docker create --workdir W -e GITHUB_ACTIONS=true -e CI=true -v ...
#     --entrypoint tail IMAGE -f /dev/null
#   docker exec CID sh -c "cat /etc/*release | grep ^ID"
#   docker exec -i --workdir W -e ... CID bash -e /__w/_temp/STEP.sh
#   docker exec -i --workdir W -e ... CID /__e/node24/bin/node ACTION.js
# with its work directory at /__w, its externals (the real Node 24 it runs
# JavaScript actions with) read-only at /__e, its tool cache at /__t and
# per-job directories at /github/home and /github/workflow.
#
# The directories live in local-binaries/ci-base/runner-replay unless
# RUNNER_REPLAY_DIR names another; Docker Desktop must share that path.
#
# WHY bash: the test is the Docker CLI commands the runner issues, run as
# the runner issues them; a host tool the dev shell does not carry.
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
# The runner's Node 24 (actions/runner src/Misc/externals.sh).
NODE24_VERSION=24.24.0

image="kandelo-ci-base:local"
homebrew=0
keep=0
while [ "$#" -gt 0 ]; do
  case "$1" in
    --image) image="${2:?--image needs a value}"; shift 2 ;;
    --homebrew) homebrew=1; shift ;;
    --keep) keep=1; shift ;;
    -h|--help) sed -n '2,12p' "$0"; exit 0 ;;
    *) echo "runner-replay-test: unknown argument $1" >&2; exit 2 ;;
  esac
done

root="${RUNNER_REPLAY_DIR:-$REPO_ROOT/local-binaries/ci-base/runner-replay}"
work="$root/_work"
temp="$work/_temp"
workdir=/__w/repo/repo
failures=0

now_ms() { perl -MTime::HiRes=time -e 'printf "%d\n", time * 1000'; }
pass() { printf 'ok    %s\n' "$1"; }
fail() { printf 'FAIL  %s\n' "$1"; failures=$((failures + 1)); }
expect() { # expect NAME EXPECTED ACTUAL
  if [ "$2" = "$3" ]; then pass "$1"; else
    fail "$1"; printf '      expected: %q\n      actual:   %q\n' "$2" "$3"; fi
}

# The runner's externals: Node 24 for the image's architecture.
case "$(docker image inspect --format '{{.Architecture}}' "$image")" in
  amd64) node_arch=x64 ;;
  arm64) node_arch=arm64 ;;
  *) echo "runner-replay-test: unsupported image architecture" >&2; exit 1 ;;
esac
externals="$root/externals-$node_arch"
if [ ! -x "$externals/node24/bin/node" ]; then
  tarball="node-v$NODE24_VERSION-linux-$node_arch.tar.gz"
  download="$root/download"
  rm -rf "$download" "$externals"
  mkdir -p "$download" "$externals/node24"
  curl -fsSL -o "$download/$tarball" "https://nodejs.org/dist/v$NODE24_VERSION/$tarball"
  curl -fsSL -o "$download/SHASUMS256.txt" "https://nodejs.org/dist/v$NODE24_VERSION/SHASUMS256.txt"
  (cd "$download" && grep " $tarball\$" SHASUMS256.txt | shasum -a 256 -c -)
  tar -xzf "$download/$tarball" -C "$externals/node24" --strip-components 1
  rm -rf "$download"
fi

rm -rf "$work"
mkdir -p "$work/repo/repo" "$temp/_github_home" "$temp/_github_workflow" \
  "$temp/_runner_file_commands" "$work/_actions" "$work/_tool"

name="kandelo-runner-replay-$$"
cleanup() {
  if [ "$keep" = 1 ]; then echo "container $name left running"; else
    docker rm -f "$name" >/dev/null 2>&1 || true; fi
}
trap cleanup EXIT

# docker create, as the runner does for a job container.
docker create --name "$name" --label kandelo-runner-replay \
  --workdir "$workdir" -e GITHUB_ACTIONS=true -e CI=true \
  -v "$work:/__w" -v "$externals:/__e:ro" -v "$temp:/__w/_temp" \
  -v "$work/_actions:/__w/_actions" -v "$work/_tool:/__t" \
  -v "$temp/_github_home:/github/home" \
  -v "$temp/_github_workflow:/github/workflow" \
  --entrypoint tail "$image" -f /dev/null >/dev/null
docker start "$name" >/dev/null
expect "the container is running" running \
  "$(docker inspect --format '{{.State.Status}}' "$name")"

# A step's `docker exec`, with the environment the runner passes.
step() { # step SCRIPT [ARGS...] < stdin
  local script="$1"; shift
  docker exec -i --workdir "$workdir" \
    -e HOME=/github/home -e GITHUB_ACTIONS=true -e CI=true \
    -e GITHUB_WORKSPACE="$workdir" -e RUNNER_TEMP=/__w/_temp \
    -e RUNNER_TOOL_CACHE=/__t -e GITHUB_ENV=/__w/_temp/_runner_file_commands/set_env \
    "$name" bash -e "/__w/_temp/$script" "$@"
}
write_step() { cat > "$temp/$1"; }

# The runner's OS check is the first exec, which starts the daemon.
start="$(now_ms)"
os_id="$(docker exec "$name" sh -c "cat /etc/*release | grep ^ID")"
boot_ms=$(( $(now_ms) - start ))
expect "the OS check reads ID=kandelo" "ID=kandelo" "$os_id"

# Per-exec overhead: a guest `true` against the native tail in the image.
start="$(now_ms)"
for _ in 1 2 3 4 5; do docker exec "$name" true; done
guest_ms=$(( ($(now_ms) - start) / 5 ))
start="$(now_ms)"
for _ in 1 2 3 4 5; do docker exec "$name" tail --version >/dev/null; done
native_ms=$(( ($(now_ms) - start) / 5 ))

write_step env.sh <<'EOF'
echo "out $(uname -s) $(id -u) $(pwd) $HOME $GITHUB_ACTIONS $1"
echo "err" >&2
test -e /.dockerenv
. /etc/homebrew/brew.env
echo "$HOMEBREW_NO_INSTALL_FROM_API $HOMEBREW_BREW_GIT_REMOTE"
EOF
out="$(step env.sh arg 2>"$root/stderr")"
expect "a step sees the guest, its user, cwd and environment" \
  "out Kandelo 1000 $workdir /github/home true arg
1 https://github.com/kandelo-dev/brew" "$out"
expect "a step's stderr is relayed apart" "err" "$(cat "$root/stderr")"

# Steps append to the runner's file commands, as `echo ... >> $GITHUB_ENV`.
write_step append.sh <<'EOF'
echo "ONE=1" >> "$GITHUB_ENV"
echo "TWO=2" >> "$GITHUB_ENV"
EOF
: > "$temp/_runner_file_commands/set_env"   # the runner creates it
step append.sh
expect "a step appends to \$GITHUB_ENV" "ONE=1 TWO=2" \
  "$(tr '\n' ' ' < "$temp/_runner_file_commands/set_env" | sed 's/ $//')"

write_step stdin.sh <<'EOF'
tr a-z A-Z
EOF
expect "stdin reaches the step and its EOF ends it" "HELLO KANDELO" \
  "$(printf 'hello kandelo\n' | step stdin.sh)"
# The runner holds stdin open without writing; the step's exit ends it.
write_step done.sh <<<'echo done'
start="$(now_ms)"
out="$(step done.sh < <(sleep 30))"
expect "a step ends while its stdin stays open" "done fast" \
  "$out $( [ $(( $(now_ms) - start )) -lt 20000 ] && echo fast || echo slow)"

write_step exit.sh <<'EOF'
echo before
exit 3
EOF
status=0; out="$(step exit.sh)" || status=$?
expect "a step's exit status is the exec's" "before 3" "$out $status"

write_step failing.sh <<'EOF'
echo one
false
echo two
EOF
status=0; out="$(step failing.sh)" || status=$?
expect "bash -e stops a failing step" "one 1" "$out $status"

write_step self-kill.sh <<'EOF'
kill -TERM $$
EOF
status=0; step self-kill.sh || status=$?
expect "a step killed by a signal exits 128+n" 143 "$status"

# The runner cancels a step by signalling the process docker exec started,
# here the shim. A native Node finds it in /proc and sends the signal.
write_step trap.sh <<'EOF'
trap 'echo "got TERM"; exit 7' TERM
echo ready
while :; do sleep 1; done
EOF
cat > "$temp/signal.js" <<'EOF'
const fs = require("fs");
const [signal, marker] = process.argv.slice(2);
for (const pid of fs.readdirSync("/proc").filter((p) => /^\d+$/.test(p))) {
  let cmdline = "";
  try { cmdline = fs.readFileSync(`/proc/${pid}/cmdline`, "utf8"); } catch {}
  if (cmdline.startsWith("bash\0") && cmdline.includes(marker)) process.kill(Number(pid), signal);
}
EOF
signal_step() { # signal_step SIGNAL SCRIPT
  local status=0 output
  step "$2" > "$root/signal.out" &
  local exec_pid=$!
  for _ in $(seq 100); do grep -q ready "$root/signal.out" 2>/dev/null && break; sleep 0.2; done
  docker exec "$name" /__e/node24/bin/node /__w/_temp/signal.js "$1" "/__w/_temp/$2"
  wait "$exec_pid" || status=$?
  output="$(cat "$root/signal.out")"
  echo "${output//$'\n'/ } $status"
}
expect "a signal to the shim reaches the guest's trap" "ready got TERM 7" \
  "$(signal_step SIGTERM trap.sh)"
write_step loop.sh <<'EOF'
echo ready
while :; do sleep 1; done
EOF
expect "a step dies of the signal its shim got" "ready 129" \
  "$(signal_step SIGHUP loop.sh)"

# The SDK's compiler, delegated to the native kandelo-cc when every path
# is one the native side shares: /usr/local, /tmp and /var/tmp, the
# container's own directories, and /__w, the runner's bind mount. The
# guest's /home/maker is its own, so a compile there stays in the guest.
cat > "$work/repo/repo/hello.c" <<'EOF'
#include <stdio.h>
int main(void) { puts("hello from cc"); return 0; }
EOF
write_step cc.sh <<'EOF'
mkdir -p "$1"
cp hello.c "$1/"
cd "$1"
cc -O2 -o hello hello.c
./hello
EOF
decisions() { # decisions PATTERN
  docker cp "$name:/run/kandelo/guest.sock.log" "$root/daemon.log" >/dev/null
  grep -cE "$1" "$root/daemon.log" || true
}
start="$(now_ms)"
expect "cc builds and runs a program in /usr/local" "hello from cc" \
  "$(step cc.sh /usr/local/src/cc-step)"
delegated_ms=$(( $(now_ms) - start ))
expect "that compile was delegated to the native SDK" 1 \
  "$(decisions ' delegated [0-9]+ cc .* ended \{"status":0\}')"
start="$(now_ms)"
expect "cc builds and runs a program in /tmp" \
  "hello from cc" "$(step cc.sh /tmp/cc-step)"
tmp_cc_ms=$(( $(now_ms) - start ))
expect "that compile was delegated too" 2 \
  "$(decisions ' delegated [0-9]+ cc .* ended \{"status":0\}')"
expect "the guest's /tmp is the container's" "0061736d" \
  "$(docker exec "$name" /__e/node24/bin/node -e \
      'console.log(require("fs").readFileSync("/tmp/cc-step/hello").subarray(0, 4).toString("hex"))')"
# Homebrew builds in /var/tmp when the user can write it (HOMEBREW_TEMP).
start="$(now_ms)"
expect "cc builds and runs a program in /var/tmp, where Homebrew builds" \
  "hello from cc" "$(step cc.sh /var/tmp/cc-step)"
var_tmp_cc_ms=$(( $(now_ms) - start ))
expect "that compile was delegated too" 3 \
  "$(decisions ' delegated [0-9]+ cc .* ended \{"status":0\}')"
write_step var-tmp.sh <<<'[ -r /var/tmp ] && [ -w /var/tmp ] && echo writable'
expect "the guest user can write /var/tmp, so Homebrew builds there" \
  "writable" "$(step var-tmp.sh)"
start="$(now_ms)"
expect "cc builds and runs a program in the guest's /home/maker" "hello from cc" \
  "$(step cc.sh /home/maker/cc-step)"
guest_cc_ms=$(( $(now_ms) - start ))
expect "that compile ran in the guest" 1 "$(decisions ' in guest [0-9]+ cc: ')"

# Docker Desktop shares host directories over virtiofs, where Landlock
# denies the delegated tool (docs/ci-base-image.md); a Linux runner's bind
# mounts are local directories.
status=0; out="$(step cc.sh "$workdir/build" 2>"$root/stderr")" || status=$?
if [ "$(docker info --format '{{.OperatingSystem}}')" = "Docker Desktop" ]; then
  printf 'skip  cc under /__w on Docker Desktop: exit %s, %s\n' "$status" "$(head -1 "$root/stderr")"
else
  expect "cc builds and runs a program under /__w" "hello from cc 0" "$out $status"
  expect "the program is WebAssembly" "0061736d" \
    "$(head -c 4 "$work/repo/repo/build/hello" | od -An -tx1 | tr -d ' \n')"
  expect "that compile was delegated too" 4 \
    "$(decisions ' delegated [0-9]+ cc .* ended \{"status":0\}')"
fi

# JavaScript actions run with the runner's own Node, natively.
expect "the runner's Node runs natively" "v$NODE24_VERSION linux" \
  "$(docker exec -i --workdir "$workdir" "$name" /__e/node24/bin/node \
      -e 'console.log(process.version, process.platform)')"
expect "native programs see the guest's /usr/local" "bin" \
  "$(docker exec "$name" /__e/node24/bin/node \
      -e 'console.log(require("fs").readdirSync("/usr/local").filter((e) => e === "bin").join())')"
# As actions/cache does: Node runs tar from PATH (the guest's) on a
# /usr/local path, and the archive is read on the host.
docker exec "$name" /__e/node24/bin/node -e '
  require("child_process").execFileSync("tar",
    ["-czf", "/__w/_temp/usr-local.tgz", "-C", "/usr/local", "bin"], { stdio: "inherit" })'
expect "tar from a native Node archives /usr/local" "bin/" \
  "$(tar -tzf "$temp/usr-local.tgz" | head -1)"
expect "docker cp reads /usr/local natively" "local/bin/" \
  "$(docker cp "$name:/usr/local" - | tar -t | grep '^local/bin/$')"

echo "first exec (daemon boot): ${boot_ms} ms"
echo "per exec: guest true ${guest_ms} ms, native tail ${native_ms} ms"
echo "cc step: ${delegated_ms} ms delegated in /usr/local, ${tmp_cc_ms} ms in /tmp, ${var_tmp_cc_ms} ms in /var/tmp, ${guest_cc_ms} ms in the guest"
echo "image: $(docker image ls --format '{{.Size}}' "$image") unpacked, $(docker image inspect --format '{{.Size}}' "$image" | awk '{printf "%.0f MB", $1 / 1e6}') compressed"

if [ "$homebrew" = 1 ]; then
  # As install.sh does, with Kandelo's brew.env remotes.
  write_step homebrew.sh <<'EOF'
set -x
mkdir -p /usr/local/Homebrew
cd /usr/local/Homebrew
git init -q
git config remote.origin.url https://github.com/kandelo-dev/brew
git config remote.origin.fetch '+refs/heads/*:refs/remotes/origin/*'
git config --bool core.autocrlf false
git config --bool core.symlinks true
git fetch --force origin
git fetch --force --tags origin
git remote set-head origin --auto
git reset --hard origin/HEAD
ln -sf ../Homebrew/bin/brew /usr/local/bin/brew
brew update --force
brew config
EOF
  start="$(now_ms)"
  status=0
  step homebrew.sh > "$root/homebrew.log" 2>&1 < /dev/null || status=$?
  echo "homebrew install: exit $status in $(( ($(now_ms) - start) / 1000 )) s; log $root/homebrew.log"
  tail -30 "$root/homebrew.log"
  if [ "$status" = 0 ]; then pass "Homebrew installs and runs"; else fail "Homebrew installs and runs"; fi
fi

docker cp "$name:/run/kandelo/guest.sock.log" "$root/daemon.log" >/dev/null
echo "daemon log: $root/daemon.log"
if [ "$failures" != 0 ]; then echo "$failures check(s) failed"; exit 1; fi
echo "all checks passed"
