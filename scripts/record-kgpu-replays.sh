#!/usr/bin/env bash
# Records the kgpu regression replays (Rust GPU slice 7, ruling J8) into
# tests/graphics/replays/: runs each program's own spec with capture on
# (test/support/kgpu-replay-capture.ts), packs each capture with the
# executor's packer (crates/gpu-executor `kgpu-replay pack`), compresses it
# with zstd, refuses one over 4 MiB, and rewrites manifest.json with each
# replay's program digest, versions and sizes.
#
# Usage (inside scripts/dev-shell.sh, after ./run.sh partial shell ... has
# built the programs):
#   scripts/record-kgpu-replays.sh [name...]
# With no names, every replay is recorded. Re-record after any change to
# KGPU_STREAM_VERSION, KGPU_PROTOCOL_VERSION or REPLAY_MIN_INTERFACE
# (crates/gpu-executor): the executor refuses a replay recorded before it.
#
# Expected images are not written here: run test/kgpu-replay.spec.ts with
# KANDELO_KGPU_REPLAY_REVIEW_DIR=<dir>, have a person review each image, and
# only then copy it to tests/graphics/replays/<name>.<engine>.png
# (tests/graphics/replays/README.md).
set -euo pipefail
set -u

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
OUT="$REPO_ROOT/tests/graphics/replays"
PROGRAMS="$REPO_ROOT/local-binaries/source-only-v1/programs/wasm32"
MAX_BYTES=$((4 << 20))
HOST="$(rustc -vV | awk '/^host/ {print $2}')"
SCRATCH="${KANDELO_AGENT_SCRATCH_DIR:-$REPO_ROOT/.scratch}"
RUN="$SCRATCH/kgpu-replays-$(date +%Y%m%d-%H%M%S)"
mkdir -p "${RUN:?}/captures" "${OUT:?}"

# name | engine | spec | test title (grep) | program the machine runs
# freeciv-early-map is captured on Chromium: every Freeciv case that
# reaches a game is Chromium-only in its spec (plan J1), so no Firefox run
# reaches the map. Its Firefox expected image still comes from a replay.
REPLAYS=(
  "cage-foot|firefox|test/kgpu-desktop.spec.ts|cage is a kgpu display machine|cage/cage-shared.zip"
  "sway-two-foots|firefox|test/kgpu-desktop.spec.ts|sway is a kgpu display machine|sway/sway-shared.zip"
  "scummvm-launcher|firefox|test/kandelo-scummvm.spec.ts|the packaged GUI data reaches the guest|scummvm/scummvm-shared.zip"
  "freeciv-main-menu|firefox|test/kandelo-freeciv.spec.ts|SDL2 client renders its main menu|freeciv/freeciv-client-shared.zip"
  "freeciv-early-map|chromium|test/kandelo-freeciv.spec.ts|1x display density.*quit an active game|freeciv/freeciv-client-shared.zip"
  "sdl2-default-shader|firefox|test/kandelo-sdl2.spec.ts|editor left|sdl2-demo/sdl2-shared.zip"
  "modeset-frame|firefox|test/kandelo-modeset.spec.ts|commits PAGE_FLIPs|modeset/modeset-shared.zip"
  "love-pong|firefox|test/kandelo-love.spec.ts|menu launches all six games|love/love-shared.zip"
  "ffplay-test-pattern|firefox|test/kandelo-ffmpeg.spec.ts|ffplay shows video in the KMS pane|ffmpeg/ffplay-shared.zip"
)

want() {
  [ "$#" -eq 1 ] && return 0
  local name="$1"; shift
  local n
  for n in "$@"; do [ "$n" = "$name" ] && return 0; done
  return 1
}

bash "$REPO_ROOT/crates/gpu-executor/build-wasm.sh" --verify-fresh \
  || { echo "the GPU executor is stale: run crates/gpu-executor/build-wasm.sh and re-run the partial" >&2; exit 1; }
cargo build -q -p kandelo-gpu-executor --features replay-tool --bin kgpu-replay --target "$HOST"
PACK="$REPO_ROOT/target/$HOST/debug/kgpu-replay"

# The specs run against this worktree's partial image, as
# `./run.sh browser --partial` serves it: every activity it carries opens
# the partial image through the dev server's partial route.
PORT="${KANDELO_PLAYWRIGHT_PORT:-5519}"
test -f "$REPO_ROOT/local-binaries/partial/partial.json" \
  || { echo "no partial image: run ./run.sh partial shell ... first (tests/graphics/replays/README.md)" >&2; exit 1; }
node --input-type=module - "$REPO_ROOT/local-binaries/partial/partial.json" "$PORT" >"$RUN/machine-urls.json" <<'JS'
import { readFileSync } from "node:fs";
const [manifest, port] = process.argv.slice(2);
const { activities } = JSON.parse(readFileSync(manifest, "utf8"));
console.log(JSON.stringify(Object.fromEntries(activities.map(p =>
  [p, `http://127.0.0.1:${port}/?profile=${p}&vfs=/@kandelo-partial/image.vfs.zst`])), null, 1));
JS
export KANDELO_PLAYWRIGHT_PORT="$PORT"
export KANDELO_TEST_PARTIAL_LIBRARY_MANIFEST="$REPO_ROOT/local-binaries/partial/partial.json"
export KANDELO_TEST_MACHINE_URLS="$RUN/machine-urls.json"
export WASM_POSIX_RESOLUTION_POLICY=source-only-v1
export WASM_POSIX_SOURCE_ONLY_BINARY_ROOT="$REPO_ROOT/local-binaries/source-only-v1"
export KANDELO_KGPU_CAPTURE_DIR="$RUN/captures"

status=0
for row in "${REPLAYS[@]}"; do
  IFS='|' read -r name engine spec title program <<<"$row"
  want "$name" "$@" || continue
  echo "== $name: $spec on $engine"
  if ! (cd "$REPO_ROOT/apps/browser-demos" && npx playwright test "$spec" --project="$engine" --grep "$title" \
        --retries=0 --reporter=line) >"$RUN/$name.log" 2>&1; then
    echo "   the spec failed; see $RUN/$name.log" >&2
  fi
  capture="$RUN/captures/$name.capture"
  if [ ! -s "$capture" ]; then
    echo "   no capture written; see $RUN/$name.log" >&2
    status=1
    continue
  fi
  digest="$(sha256sum "$PROGRAMS/$program" | awk '{print $1}')"
  if ! header="$("$PACK" pack "$capture" "$digest" "$RUN/$name.kgr")"; then
    status=1
    continue
  fi
  zstd -q -f -19 --long=27 "$RUN/$name.kgr" -o "$RUN/$name.kgr.zst"
  bytes="$(wc -c <"$RUN/$name.kgr.zst" | tr -d ' ')"
  if [ "$bytes" -gt "$MAX_BYTES" ]; then
    echo "   $name is $bytes bytes compressed, over the 4 MiB cap: not kept" >&2
    echo "$name|$bytes|$header" >>"$RUN/over-cap.txt"
    status=1
    continue
  fi
  cp "$RUN/$name.kgr.zst" "$OUT/$name.kgr.zst"
  printf '%s\n' "{\"name\":\"$name\",\"engine\":\"$engine\",\"spec\":\"$spec\",\"program\":\"$program\",\"header\":$header}" \
    >>"$RUN/entries.jsonl"
  echo "   kept: $bytes bytes ($header)"
done

# The manifest: every kept replay, new entries replacing old ones by name.
node --input-type=module - "$OUT" "$RUN/entries.jsonl" <<'JS'
import { createHash } from "node:crypto";
import { existsSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
const [out, entries] = process.argv.slice(2);
const path = join(out, "manifest.json");
const manifest = existsSync(path) ? JSON.parse(readFileSync(path, "utf8")) : { replays: [] };
manifest.format = "kgpu-replay v1 (crates/gpu-executor/src/replay.rs), zstd";
const fresh = existsSync(entries) ? readFileSync(entries, "utf8").trim().split("\n").filter(Boolean).map(l => JSON.parse(l)) : [];
for (const e of fresh) {
  const file = `${e.name}.kgr.zst`;
  const bytes = readFileSync(join(out, file));
  const entry = {
    name: e.name, file, fileSha256: createHash("sha256").update(bytes).digest("hex"), fileBytes: bytes.byteLength,
    capturedOn: e.engine, spec: e.spec, program: e.program, programSha256: e.header.programSha256,
    stream: e.header.stream, protocol: e.header.protocol, shellInterface: e.header.shellInterface,
    present: e.header.present, backing: e.header.backing, replayBytes: e.header.bytes,
  };
  manifest.replays = manifest.replays.filter(r => r.name !== e.name).concat(entry);
}
manifest.replays.sort((a, b) => a.name.localeCompare(b.name));
writeFileSync(path, JSON.stringify(manifest, null, 2) + "\n");
JS
echo "captures and logs: $RUN"
exit "$status"
