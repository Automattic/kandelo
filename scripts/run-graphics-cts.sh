#!/usr/bin/env bash
# Run upstream dEQP-GLES2, dEQP-GLES3 or dEQP-EGL, chunked, in one browser
# engine, with complete per-case accounting. One command per suite and host:
#
#   scripts/run-graphics-cts.sh <gles2|gles3|egl> <chromium|firefox|webkit> [selector] [--strict]
#   scripts/run-graphics-cts.sh <gles2|gles3|egl> <chromium|firefox|webkit> --caselist [group]
#
# --caselist runs no cases: the executable writes the cases it registers
# (--deqp-runmode=txt-caselist) on the same computer a run uses, and the
# script turns that list into <out>/<suite>-cases.txt.gz and prints its
# count and SHA256, the inventory tests/graphics/cts-plan.mjs pins. With a
# group (functional.transform_feedback), only that subtree is listed, to
# find where an enumeration stops; a subtree list is never an inventory.
#
# The graphics-cts package links the Rust driver (crates/kandelo-gl)
# through the SDK sysroot's libEGL and libGLESv2. Each chunk runs on a kgpu
# display computer (apps/browser-demos/test/graphics-cts-suite.run.ts); Node
# has no WebGL 2 renderer for the driver, so it is not a host. The runner
# launches each executable into a memory group that has the GPU, so the
# kernel runs the package's grouped output (its -shared.zip), and fails a
# run whose process is not a group participant. GLES2 and GLES3 render into
# hidden 512x512 GBM windows.
#
# selector: all (default), a top-level group (functional, info, ...), a
# family (functional.fbo or dEQP-GLES2.functional.fbo), a group below a
# family (functional.robustness.reset_context), a legacy GLES2 name
# (negative-state, negative-api, color-clear), an exact case name, or a
# comma-separated union. Environment:
#   KANDELO_CTS_OUT          result directory (default .scratch/graphics-cts-runs/<suite>-<host>-<time>)
#   KANDELO_CTS_CHUNK_SIZE   cases per chunk (default 100 GLES2 and GLES3, 50 EGL)
#   KANDELO_CTS_CHUNKS       comma-separated chunk IDs to rerun only those
#   KANDELO_CTS_ATTEMPT_BASE_MS  time for the guest to reach its first case (default 60000)
#   KANDELO_CTS_CASE_MS      time from one dEQP "Test case" line to the next (default 600000)
#   KANDELO_CTS_MAX_ATTEMPTS resumes per chunk after attributed crashes (default 8)
#   KANDELO_CTS_STRICT=1     same as --strict
#   KANDELO_CTS_KGPU_SURFACE window (default) or pbuffer: GLES2's and GLES3's surfaces; pbuffer uses
#                            surfaceless pbuffers, for comparison
# Writes plan.json, <host>/<chunk>.json, <host>/qpa/*.qpa, summary.json and
# cases.tsv. Without --strict the exit status reports only runner failures, and
# a run in which no case gave a result is one;
# with --strict any Fail/Crash/Timeout/Missing (or other non-passing upstream
# status) also fails. NotSupported and Missing are never counted as Pass.
set -euo pipefail
repo_root="$(cd "$(dirname "$0")/.." && pwd)"
usage() {
    echo "usage: $0 <gles2|gles3|egl> <chromium|firefox|webkit> [selector] [--strict]" >&2
    echo "       $0 <gles2|gles3|egl> <chromium|firefox|webkit> --caselist [group]" >&2
    exit 2
}
strict="${KANDELO_CTS_STRICT:-0}" caselist=0
positional=()
while [[ $# -gt 0 ]]; do
    case "$1" in
        --strict) strict=1 ;;
        --caselist) caselist=1 ;;
        -*) usage ;;
        *) positional+=("$1") ;;
    esac
    shift
done
[[ ${#positional[@]} -ge 2 && ${#positional[@]} -le 3 ]] || usage
suite="${positional[0]}" host="${positional[1]}" selector="${positional[2]:-all}"
case "$suite" in gles2|gles3|egl) ;; *) usage ;; esac
[[ "$caselist" == 0 || "$strict" == 0 ]] || usage
case "$host" in chromium|firefox|webkit) ;; *) usage ;; esac
if [[ -n "${PWDEBUG:-}" && "${PWDEBUG}" != 0 ]]; then
    echo "Graphics CTS requires PWDEBUG unset or 0 to keep browser checks headless." >&2
    exit 2
fi
# The GLES2 surface switch (tests/graphics/cts-guest.ts, ctsKgpuSurface).
# Unset means window; set, even empty, it must name one, as ctsKgpuSurface
# requires (Tasks 6-7 review m5).
case "${KANDELO_CTS_KGPU_SURFACE-window}" in window|pbuffer) ;; *)
    echo "KANDELO_CTS_KGPU_SURFACE must be window or pbuffer." >&2; exit 2 ;;
esac
out="${KANDELO_CTS_OUT:-$repo_root/.scratch/graphics-cts-runs/$suite-$host-$(date +%Y%m%d-%H%M%S)}"
mkdir -p "$out"
out="$(cd "$out" && pwd)"

node --test "$repo_root/tests/graphics/cts-plan.test.mjs" "$repo_root/tests/graphics/cts-accounting.test.mjs" \
    "$repo_root/tests/graphics/cts-qpa.test.mjs" "$repo_root/tests/graphics/cts-progress.test.mjs"
if [[ "$caselist" == 1 ]]; then
    subtree=()
    [[ ${#positional[@]} -eq 3 ]] && subtree=(--subtree "${positional[2]}")
    node "$repo_root/tests/graphics/cts-run.mjs" caselist --suite "$suite" --host "$host" "${subtree[@]}" --out "$out"
    export KANDELO_CTS_PLAN="$out/plan.json" KANDELO_CTS_OUT="$out"
    (cd "$repo_root/apps/browser-demos" && node node_modules/@playwright/test/cli.js test \
        --config playwright.graphics-cts-suite.config.ts --project "$host" --workers 1 --retries 0 \
        --output "$out/$host/playwright")
    if [[ ${#subtree[@]} -eq 0 ]]; then
        node "$repo_root/tests/graphics/cts-run.mjs" inventory --suite "$suite" \
            --from "$out/$host/caselist.txt" --out "$out/$suite-cases.txt.gz"
        echo "inventory: $out/$suite-cases.txt.gz (run record: $out/$host/caselist.json)"
    else
        echo "subtree list: $out/$host/caselist.txt (not an inventory)"
    fi
    exit 0
fi
plan_arguments=(plan --suite "$suite" --host "$host" --selector "$selector" --out "$out")
[[ -n "${KANDELO_CTS_CHUNK_SIZE:-}" ]] && plan_arguments+=(--chunk-size "$KANDELO_CTS_CHUNK_SIZE")
[[ -n "${KANDELO_CTS_CHUNKS:-}" ]] && plan_arguments+=(--chunks "$KANDELO_CTS_CHUNKS")
node "$repo_root/tests/graphics/cts-run.mjs" "${plan_arguments[@]}"

export KANDELO_CTS_PLAN="$out/plan.json" KANDELO_CTS_OUT="$out"
runner_status=0
(cd "$repo_root/apps/browser-demos" && node node_modules/@playwright/test/cli.js test \
    --config playwright.graphics-cts-suite.config.ts --project "$host" --workers 1 --retries 0 \
    --output "$out/$host/playwright") || runner_status=$?

summary_arguments=(summarize --out "$out" --engines "$host")
[[ "$strict" == 1 ]] && summary_arguments+=(--strict)
summary_status=0
node "$repo_root/tests/graphics/cts-run.mjs" "${summary_arguments[@]}" || summary_status=$?
echo "results: $out/summary.json $out/cases.tsv"
if [[ $runner_status -ne 0 ]]; then
    echo "runner exited $runner_status: chunks without results are counted as Missing" >&2
    exit "$runner_status"
fi
exit "$summary_status"
