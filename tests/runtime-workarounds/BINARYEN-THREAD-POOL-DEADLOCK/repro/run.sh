#!/usr/bin/env bash
# Self-judging reproduction: Binaryen hangs at startup when the system refuses
# it a thread after it has made at least one. It means to go on without threads
# then ("failed to create a thread - don't use multithreading").
#
# refuse-thread.c, loaded into an unchanged program, makes the call number N of
# pthread_create return EAGAIN and ends the process after 5 seconds.
# Controls: no thread refused, and the first one refused, which works.
#
# It judges wasm-opt itself. Where that cannot catch the refusal at all, as
# version 134 on macOS (it aborts with an uncaught std::system_error), it judges
# the file with the fault instead: threads.cpp of the same version, unchanged, in
# binaryen-134/.
#
# Usage (from any directory): bash run.sh
# WASM_OPT, CC and CXX select the tools (default: wasm-opt, cc and c++ on PATH).
# CC and CXX have to build for this machine.
# The last line is REPRO-VERDICT {"verdict": ..., "details": ...}.
set -u
here="$(cd "$(dirname "$0")" && pwd)"
tool="${WASM_OPT:-wasm-opt}"
cc="${CC:-cc}"
cxx="${CXX:-c++}"

verdict() {
  local details="$2"
  details="${details//\\/\\\\}"
  details="${details//\"/\\\"}"
  details="${details//$'\n'/\\n}"
  printf 'REPRO-VERDICT {"verdict": "%s", "details": "%s"}\n' "$1" "$details"
  exit 0
}

version="$("$tool" --version 2>/dev/null | head -n 1)"
[ -n "$version" ] || verdict inconclusive "cannot run $tool"

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
case "$(uname -s)" in
  Darwin) preload=DYLD_INSERT_LIBRARIES; library="$work/refuse-thread.dylib"; flags=(-dynamiclib) ;;
  *) preload=LD_PRELOAD; library="$work/refuse-thread.so"; flags=(-shared -fPIC -pthread -ldl) ;;
esac
"$cc" "$here/refuse-thread.c" -o "$library" "${flags[@]}" 2> "$work/cc.err" ||
  verdict inconclusive "$version: $cc cannot build refuse-thread.c: $(head -n 3 "$work/cc.err")"
printf '(module (func (export "f") (result i32) (i32.add (i32.const 1) (i32.const 2))))\n' > "$work/in.wat"

# Run a program with a pool of four threads and refuse the one with this number.
# Prints finished, hung (ended by SIGALRM: 128 + 14), uncaught, or what else
# happened.
run() {
  local number="$1" status
  shift
  # env sets the variable for this program alone.
  env "$preload=$library" REFUSE_THREAD="$number" TIME_LIMIT=5 BINARYEN_CORES=4 "$@" > /dev/null 2> "$work/err"
  status=$?
  if [ "$number" != 0 ] && ! grep -q 'refused a thread' "$work/err"; then
    echo "not refused (exit $status)"
  elif [ "$status" = 142 ]; then echo hung
  elif [ "$status" = 0 ]; then echo finished
  elif [ "$status" = 134 ] && grep -q 'system_error' "$work/err"; then echo uncaught
  else echo "exit $status: $(head -n 2 "$work/err")"
  fi
} 2>/dev/null

# Judge what was named first: the rest is a command.
judge() {
  local what="$1" none first second
  shift
  none="$(run 0 "$@")"
  first="$(run 1 "$@")"
  [ "$none" = finished ] && [ "$first" = uncaught ] && return
  second="$(run 2 "$@")"
  if [ "$none" != finished ] || [ "$first" != finished ]; then
    verdict inconclusive "$what: controls failed (no thread refused: $none; the first refused: $first)"
  fi
  case "$second" in
    hung) verdict reproduced "$what: hangs when its second thread is refused; finishes when none or the first is" ;;
    finished) verdict not-reproduced "$what: finishes when its second thread is refused" ;;
    *) verdict inconclusive "$what: unexpected result with the second thread refused: $second" ;;
  esac
}

judge "$version" "$tool" "$work/in.wat" -O2 -o "$work/out.wasm"

# It does not catch the refusal. Its version must be that of the file.
case "$version" in
  "wasm-opt version 134"*) ;;
  *) verdict inconclusive "$version aborts when a thread is refused, and binaryen-134/ is of another version" ;;
esac
"$cxx" -std=c++20 -O2 -pthread -I "$here/binaryen-134" -I "$here/stubs" \
  "$here/binaryen-134/threads.cpp" "$here/pool.cpp" -o "$work/pool" 2> "$work/cxx.err" ||
  verdict inconclusive "$version: $cxx cannot build threads.cpp: $(head -n 3 "$work/cxx.err")"
judge "$version aborts when a thread is refused; its threads.cpp built here" "$work/pool"
verdict inconclusive "$version: threads.cpp built here does not catch the refusal either"
