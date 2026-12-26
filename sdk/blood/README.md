# Blood on Kandelo

Status: prototype. A patched [Blood](https://github.com/anomalyco/blood)
0.0.23 compiler on the build machine emits LLVM IR for Kandelo, and the
program links through the Kandelo C SDK. `test/hello` runs on
Node.js. Browsers are not tested. Blood's `std` has no Kandelo branch yet,
so a program gets `std.sys.Stdio` and one thread only: no files, processes,
sockets or threads. The Blood compiler does not run inside Kandelo.

The target is `wasm32-unknown-kandelo`, short name `wasm32-kandelo`. It
uses the existing Kandelo wasm32 musl sysroot and links statically.

## Patch

`blood-0.0.23-kandelo.patch` applies to upstream Blood `v0.0.23`
(`f3fc22cb0beab5bef698feaf274a7d472deb61af`). Its header gives the purpose
of each change and the exit condition. Blood is pre-alpha, so expect to
rebase the patch at each release.

## Build the compiler

Blood builds itself. Put the upstream `v0.0.23` release compiler for the
build machine on `PATH` as `blood`, then build the patched compiler and its
standard library store from the patched source:

```sh
git clone --branch v0.0.23 https://github.com/anomalyco/blood /path/to/blood-src
cd /path/to/blood-src
git apply /path/to/kandelo/sdk/blood/blood-0.0.23-kandelo.patch
blood build --dev blood.drive.main -o /path/to/blood-kandelo/blood
/path/to/blood-kandelo/blood build --std-store /path/to/blood-kandelo/std-store
```

A compiler reads only the store it built. Rebuild the store after each
compiler rebuild.

## Build a program

Run `build-program.sh` in the Blood project directory. The patched compiler
emits an IR bundle, `wasm32posix-cc` compiles and links it, then the script
applies Kandelo's fork instrumentation and stamps the current guest ABI
contract. The dev shell does not forward `BLOOD_STD_STORE`, so set it
inside:

```sh
scripts/dev-shell.sh bash -c 'cd sdk/blood/test/hello &&
    BLOOD_STD_STORE=/path/to/blood-kandelo/std-store \
    ../../build-program.sh /path/to/blood-kandelo/blood \
    /path/to/hello.wasm hello.main --db /path/to/blood-db'
scripts/dev-shell.sh ./node_modules/.bin/tsx examples/run-example.ts /path/to/hello.wasm </dev/null
```

`--db` keeps Blood's build store outside the checkout. The program prints
`hello from Blood on Kandelo`.

The Node runner expects the kernel artifact from `./run.sh build kernel`.

`blood build --target wasm32-unknown-kandelo` without `--emit ir` is
refused. Blood links a WebAssembly executable with a direct `wasm-ld` call,
which cannot add Kandelo's sysroot, linker flags, fork instrumentation or
ABI stamp.
