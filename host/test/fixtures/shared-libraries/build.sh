#!/usr/bin/env bash
# Build the shared-library fixture into a new directory. WHY shell: it only
# runs the SDK's compiler and instrumenter, as a package's build system does.
# KANDELO_FIXTURE_ARCH=wasm64 builds it for memory64.
set -euo pipefail
SRC="$(cd "$(dirname "$0")" && pwd)"
REPO="$(cd "$SRC/../../../.." && pwd)"
OUT="$1"
mkdir -p "$OUT/link" "$OUT/static" "$OUT/incompatible" "$OUT/run-path"
STATIC_CC=wasm32-kandelo-cc
if [ "${KANDELO_FIXTURE_ARCH:-wasm32}" = wasm64 ]; then STATIC_CC=wasm64-kandelo-cc; fi
# Not named CC: the dev shell exports that, and cargo below would use it.
LIBRARY_CC="$STATIC_CC -fkandelo-shared-libraries -O2"
# The programs read library variables, whose addresses are known at start.
PROGRAM_CC="$STATIC_CC -O2 -fPIC"
instrument() { "$REPO/scripts/run-wasm-fork-instrument.sh" "$@"; }

library() { # name, output directory, extra compiler arguments...
    local name=$1 out=$2; shift 2
    $LIBRARY_CC -shared "$SRC/$name.c" "$@" -Wl,-soname,"lib$name.so.1" -o "$OUT/link/lib$name.so"
    instrument --entry env.fork "$OUT/link/lib$name.so" -o "$out/lib$name.so.1"
}
program() { # output, compiler arguments...
    local out=$1; shift
    "$@" -o "$out.linked"
    instrument "$out.linked" -o "$out.wasm"
}

# A later libbase that dropped a function its users still need.
library base "$OUT/incompatible" -Dbase_sum=base_sum_v2
library base "$OUT"
# A libtop with a run path of its own, in two options as build tools give it.
library top "$OUT/run-path" -L"$OUT/link" -lbase -Wl,-rpath,/none -Wl,-rpath,'/none:$ORIGIN/../lib'
library top "$OUT" -L"$OUT/link" -lbase
program "$OUT/program-a" $PROGRAM_CC "$SRC/program-a.c" -L"$OUT/link" -ltop -lbase
program "$OUT/program-b" $PROGRAM_CC "$SRC/program-b.c" -L"$OUT/link" -ltop -lbase
program "$OUT/program-b-runpath" $PROGRAM_CC "$SRC/program-b.c" -L"$OUT/link" -ltop -lbase -Wl,-rpath,/opt/fixture/lib
program "$OUT/program-b-origin" $PROGRAM_CC "$SRC/program-b.c" -L"$OUT/link" -ltop -lbase \
    -Wl,-rpath,'/none:$ORIGIN/../lib:${ORIGIN}/none'
# Libraries and a program built as on other systems, with no option of
# Kandelo's. The program uses library variables and functions' addresses.
for name in plain plain-user; do
    $STATIC_CC -O2 -fPIC -shared "$SRC/$name.c" -L"$OUT/link" $([ $name = plain ] || echo -lplain) \
        -Wl,-soname,"lib$name.so.1" -o "$OUT/link/lib$name.so"
    instrument --entry env.fork "$OUT/link/lib$name.so" -o "$OUT/lib$name.so.1"
done
program "$OUT/program-plain" $STATIC_CC -O2 "$SRC/program-plain.c" -L"$OUT/link" -lplain-user -lplain
program "$OUT/static/program-plain" $STATIC_CC -O2 "$SRC/program-plain.c" "$SRC/plain.c" "$SRC/plain-user.c"
# The same for a library's thread-local variables.
for name in local local-user; do
    $STATIC_CC -O2 -fPIC -shared "$SRC/$name.c" -L"$OUT/link" $([ $name = local ] || echo -llocal) \
        -Wl,-soname,"lib$name.so.1" -o "$OUT/link/lib$name.so"
    instrument --entry env.fork "$OUT/link/lib$name.so" -o "$OUT/lib$name.so.1"
done
program "$OUT/program-local" $STATIC_CC -O2 "$SRC/program-local.c" -L"$OUT/link" -llocal-user -llocal
program "$OUT/static/program-local" $STATIC_CC -O2 -DSTATIC_LIBRARIES "$SRC/program-local.c" "$SRC/local.c" \
    "$SRC/local-user.c"
# A program names only the first of two libraries, and only the second needs
# fork() and threads. The link finds the second beside the first, in the
# first's run path (also at another place on this computer), or with -L.
mkdir -p "$OUT/indirect/deep" "$OUT/indirect/beside"
$STATIC_CC -O2 -fPIC -shared "$SRC/deep.c" -Wl,-soname,libdeep.so.1 -o "$OUT/indirect/deep/libdeep.so.1"
ln -s libdeep.so.1 "$OUT/indirect/deep/libdeep.so"
instrument --entry env.fork "$OUT/indirect/deep/libdeep.so.1" -o "$OUT/libdeep.so.1"
cp "$OUT/indirect/deep/libdeep.so.1" "$OUT/indirect/beside"
indirect() { # name, run path of libmiddle, extra arguments of the program...
    local name=$1 run_path=$2 out=$OUT/indirect/$1; shift 2
    mkdir -p "$out"
    $STATIC_CC -O2 -fPIC -shared "$SRC/middle.c" -L"$OUT/indirect/deep" -ldeep -Wl,-soname,libmiddle.so.1 \
        -Wl,-rpath,"$run_path" -o "$out/libmiddle.so"
    program "$OUT/indirect-$name" $STATIC_CC -O2 "$SRC/program-indirect.c" -L"$out" -lmiddle "$@"
}
indirect beside /none
instrument --entry env.fork "$OUT/indirect/beside/libmiddle.so" -o "$OUT/libmiddle.so.1"
indirect run-path "$OUT/indirect/deep"
indirect origin '/none:$ORIGIN/../deep'
indirect mapped /guest/lib/deep -Wl,--kandelo-path-map=/guest/lib="$OUT/indirect"
indirect searched /none -L"$OUT/indirect/deep"
# The program doesn't call the second one either, but names it.
indirect named /none "$OUT/indirect/deep/libdeep.so.1"
# What a library's link options ask for. The version script comes in an
# argument of its own, as krb5 names it.
value=0
for name in one two three; do
    value=$((value + 1))
    $STATIC_CC -O2 -fPIC -shared "$SRC/option.c" -DLIBRARY=$name -DVALUE=$value -Wl,-soname,"lib$name.so.1" \
        $([ $name = two ] && echo -Wl,-z,nodelete) -Wl,--no-undefined \
        -Wl,--version-script "$SRC/option.map" -lkandelo-mprotect -o "$OUT/link/lib$name.so"
    instrument --entry env.fork "$OUT/link/lib$name.so" -o "$OUT/lib$name.so.1"
done
program "$OUT/program-options" $STATIC_CC -O2 "$SRC/probe.c" "$SRC/program-options.c" -L"$OUT/link" \
    -Wl,--push-state,--as-needed -ltwo -Wl,--pop-state -lone -ldl
# Which of the libraries it names a program records, without options and with
# --no-as-needed.
$STATIC_CC -O2 -fPIC -shared "$SRC/silent.c" -Wl,-soname,libsilent.so.1 -o "$OUT/link/libsilent.so"
instrument --entry env.fork "$OUT/link/libsilent.so" -o "$OUT/libsilent.so.1"
program "$OUT/program-needed" $STATIC_CC -O2 "$SRC/program-needed.c" -L"$OUT/link" -lsilent -lthree -lone -ldl
program "$OUT/program-all" $STATIC_CC -O2 "$SRC/program-needed.c" -L"$OUT/link" \
    -Wl,--no-as-needed -lsilent -lthree -lone -ldl
# A library of data, loaded after one with code.
$STATIC_CC -O2 -fPIC -shared "$SRC/data.c" -Wl,-soname,libdata.so.1 -o "$OUT/link/libdata.so"
instrument --entry env.fork "$OUT/link/libdata.so" -o "$OUT/libdata.so.1"
program "$OUT/program-data" $STATIC_CC -O2 "$SRC/program-data.c" -L"$OUT/link" -lone -ldata
# A library with an atexit() handler, and a program that unloads it.
$STATIC_CC -O2 -fPIC -shared "$SRC/leaving.c" -Wl,-soname,libleaving.so.1 -o "$OUT/link/libleaving.so"
instrument --entry env.fork "$OUT/link/libleaving.so" -o "$OUT/libleaving.so.1"
program "$OUT/program-leaving" $STATIC_CC -O2 "$SRC/program-leaving.c" -ldl
# A library with pthread_atfork() handlers, and a program that unloads it.
$STATIC_CC -O2 -fPIC -shared "$SRC/forking.c" -Wl,-soname,libforking.so.1 -o "$OUT/link/libforking.so"
instrument --entry env.fork "$OUT/link/libforking.so" -o "$OUT/libforking.so.1"
program "$OUT/program-forking" $STATIC_CC -O2 "$SRC/program-forking.c" -ldl -pthread
# A program that opens the libraries by name instead of linking them.
program "$OUT/program-c" $STATIC_CC -O2 -ldl "$SRC/program-c.c" -Wl,--export-dynamic \
    $(printf -- "-Wl,-u,%s " puts fflush strcat strstr dlclose __cxa_atexit)
# The same files translated for a memory group, which only wasm32 has. The
# translator records the digest of the stamped file.
if [ "${KANDELO_FIXTURE_ARCH:-wasm32}" = wasm32 ]; then
    mkdir -p "$OUT/grouped"
    for file in program-a.wasm program-b.wasm program-c.wasm libbase.so.1 libtop.so.1; do
        side=
        case $file in lib*) side=--side-module ;; esac
        cargo xtask stamp-abi-contract "$OUT/$file"
        wasm32-kandelo-shared-memory $side "$OUT/$file" -o "$OUT/grouped/$file" >/dev/null
    done
fi
# The same programs without shared libraries.
program "$OUT/static/program-b" $STATIC_CC -O2 "$SRC/program-b.c" "$SRC/top.c" "$SRC/base.c"
program "$OUT/static/program-a" $STATIC_CC -O2 -DSTATIC_LIBRARIES "$SRC/program-a.c" "$SRC/top.c" "$SRC/base.c" -Wl,--export-dynamic
