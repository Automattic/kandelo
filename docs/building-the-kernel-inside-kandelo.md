# Building Kandelo's kernel inside Kandelo

Kandelo's kernel is a Rust program, and Rust runs on Kandelo. So a Kandelo
machine can build the kernel, and then Kandelo can boot from it. This page
says how to do that, and [what was proven](#what-was-proven) when it was first
done.

You need Docker on an x86-64 Linux machine with 16 GB of memory. On a GitHub
runner with 4 cores, all the steps together take about half an hour.

## Start a machine that compiles for itself

`ghcr.io/kandelo-dev/brew` is a container image with one Kandelo machine in it,
and Homebrew installed in that machine. Every program on its `PATH` runs in
Kandelo. As shipped, its C compiler and linker hand their work to
[native Clang](sdk-guide.md#turning-it-on) to save time. Turn that off first by
removing one setting:

```sh
docker create --name kandelo --privileged --entrypoint tail \
  ghcr.io/kandelo-dev/brew:main -f /dev/null
docker cp kandelo:/etc/opt/kandelo/guest-daemon.json shipped.json
jq 'del(.sdkToolDelegation)' shipped.json > guest-daemon.json
docker cp guest-daemon.json kandelo:/etc/opt/kandelo/guest-daemon.json
docker start kandelo
docker exec -it kandelo bash
```

## Build the kernel

Run the rest in that shell, which is Kandelo's own Bash.

```sh
brew update
brew install rust lld wasm-fork-instrument jq cmake
export PATH="$(brew --prefix lld)/bin:/tmp/tools:$PATH"
export CARGO_TARGET_WASM32_UNKNOWN_UNKNOWN_LINKER=wasm-ld
export CARGO_TARGET_WASM64_UNKNOWN_UNKNOWN_LINKER=wasm-ld
export WASM_POSIX_FORK_INSTRUMENT="$(brew --prefix wasm-fork-instrument)/bin/wasm-fork-instrument"
export RUSTC_BOOTSTRAP=1 CARGO_BUILD_JOBS=2
```

`RUSTC_BOOTSTRAP=1` lets a released Rust build the parts of the standard
library that the kernel uses, which otherwise needs a nightly. Two jobs at a
time keep the build within 16 GB.

The recipe checks the finished kernel with `wasm-objdump`, from
[WABT](https://github.com/WebAssembly/wabt). It has no Homebrew formula for
Kandelo yet, so build it:

```sh
cd /tmp
curl -fsSLO https://github.com/WebAssembly/wabt/releases/download/1.0.42/wabt-1.0.42.tar.xz
tar xf wabt-1.0.42.tar.xz
cmake -S wabt-1.0.42 -B wabt-build -DCMAKE_BUILD_TYPE=Release \
  -DBUILD_TESTS=OFF -DBUILD_LIBWASM=OFF -DUSE_INTERNAL_SHA256=ON
cmake --build wabt-build --target wasm-objdump -j3
mkdir -p /tmp/tools && cp wabt-build/wasm-objdump /tmp/tools/
```

Then build the kernel with the recipe that every other build uses:

```sh
git clone --filter=blob:none https://github.com/Automattic/kandelo /tmp/kandelo
cd /tmp/kandelo
WASM_POSIX_DEP_OUT_DIR=/tmp/out bash packages/registry/kernel/build-kernel.sh
```

`/tmp/out/kandelo-kernel.wasm` appears only if the kernel passes the recipe's
checks of what it exports and how it starts programs.

## Boot from it

Outside the machine, make a second container with the same settings, and give
it the new kernel before starting it:

```sh
docker cp kandelo:/tmp/out/kandelo-kernel.wasm .
docker create --name kandelo2 --privileged --entrypoint tail \
  ghcr.io/kandelo-dev/brew:main -f /dev/null
docker cp guest-daemon.json kandelo2:/etc/opt/kandelo/guest-daemon.json
docker cp kandelo-kernel.wasm kandelo2:/opt/kandelo/guest/kernel.wasm
docker start kandelo2
docker exec -it kandelo2 bash
```

The kernel must come from a commit that the image's host and programs work
with. If it does not, the machine refuses to start or refuses its programs and
says which versions disagree. `docker inspect` shows the image's commit in its
labels.

## What was proven

On 2027-01-01, [this run](https://github.com/kandelo-dev/homebrew-core/actions/runs/53062678156) did all of it on GitHub's runners, for commit
[`7e46b1e89a`](https://github.com/Automattic/kandelo/commit/7e46b1e89a93945f03e4cb0bc6ed0ce5b32d6b7c).
That commit is the one the container image was made from, which was not yet on
`develop`, and the one change that lets a released Rust build the kernel.

- **Kandelo built the kernel.** Homebrew's Rust 1.100.1 compiled it and LLD
  linked it, both as Kandelo programs, including Rust's `core` and `alloc`
  from source. It passed every check in `build-kernel.sh`.
- **Nothing outside helped.** Delegation was off, the native compilers and
  linkers were deleted from the container, and a record of every program the
  runner started contains no compiler or linker.
- **Kandelo runs on it.** A new machine booted from that kernel under Node.js.
  It ran Bash jobs, forks, signals, Ruby, tar, Git, Homebrew and a network
  request, and compiled and ran a C program. The kernel also passed the whole
  Wasmtime smoke test, `scripts/test-wasmtime-smoke.sh`.
- **It can do it again.** The machine running that kernel built the kernel once
  more, and the result was the same, byte for byte.

Each build took about 20 minutes. The official Rust release on the same kind of
runner, outside Kandelo, took 2 to 2.5 minutes. The programs in the machine used
8 GB of memory at the peak, and the container 11 to 13 GB with cached files.

### Compared with a kernel built on Linux

A kernel contains some of its build's folder names, so these comparisons use
the same folders everywhere.

The official Rust 1.100.1 release on Linux builds a slightly different kernel
from the same source: 6,693,081 bytes, and 6,693,004 from Kandelo. The two
compilers differ in three ways, and none of them is a fault:

- Homebrew's Rust names itself differently, and runs on another kind of
  machine. Cargo mixes both into the names of symbols.
- Homebrew's Rust uses LLVM 23.1.8, and the official release 23.1.5.
- LLVM sorts with the C library's `qsort`, which may leave equal elements in
  any order. Kandelo's `qsort` orders them differently from glibc's, musl's and
  macOS's. That changed the order of some branches in two functions.

With those three made the same on Linux (Homebrew's Rust and LLVM, Kandelo's
name for the machine, and Kandelo's `qsort`), Linux builds **exactly the kernel
that Kandelo built**:

```text
fe639096a1e3a126c06ec21d47fa69567052de75fa11dbc91185cab682c13235
```
