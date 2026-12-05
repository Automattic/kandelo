# kandelo-gl: the Rust EGL and OpenGL ES 2.0 driver as a package

This library package builds `crates/kandelo-gl` once, through the normal
package resolver, and publishes the one archive under the two names programs
link: `lib/libEGL.a` and `lib/libGLESv2.a` (Rust GPU slice 6, ruling H1,
`docs/plans/2026-12-01-rust-gpu-slice6-plan.md`). The driver reaches the GPU
only through the `kandelo.kgpu.v2` program extension; it has no `host_gl_*`
import.

**Removal condition.** Slice 8 puts the driver in the SDK sysroot in its
world rebuild (ruling F16). Programs then link it through the sysroot and
this package is deleted.

## Why one archive under two names

A program's ordinary link line names both libraries (`-lEGL -lGLESv2`, from
`egl.pc` and `glesv2.pc`). wasm-ld adds each archive's symbols as lazy
symbols, and the first archive that names a symbol keeps it, so a program
that links both names takes every member from one copy and gets no
duplicate-symbol error (`host/test/kgpu-gl-link.test.ts`,
`links_once_with_both_names`).

## Linking a program against it

A package that moves to the kgpu stack:

1. declares `kandelo-gl@0.1.0` in `depends_on`;
2. sources `scripts/kandelo-gl-sysroot.sh` after
   `scripts/package-build-roots.sh`, and declares it as a build input;
3. calls `kandelo_package_use_kandelo_gl LABEL [DEP...]`. It prepares the
   recipe's private sysroot from this checkout's sysroot (with the
   compiled dependencies named, as `kandelo_package_prepare_private_sysroot`
   takes them), replaces its `libEGL.a` and `libGLESv2.a` with this
   package's, and exports `WASM_POSIX_SYSROOT`;
4. links as before: `egl.pc`, `glesv2.pc`, `-lEGL`, `-lGLESv2` and the
   Khronos headers are unchanged;
5. runs `scripts/check-kgpu-gl-imports.py PROGRAM.wasm` on each linked GL
   program (`--no-gpu` for a program in the package that draws nothing),
   and declares the check and `abi/program-extensions.json`, the registry
   it reads, as build inputs.

Each of the three inputs must be declared: an undeclared one is a gate the
cache key does not cover, so a tightened rule or a new registered
extension would not re-check a cached output.

The SDK sysroot is not changed, so only packages that depend on
`kandelo-gl` re-key. The helper is a file of its own because
`scripts/package-build-roots.sh` is a global input of every package's cache
key.

A linked program draws only as a memory-group member on a kgpu display
machine. Anywhere else its EGL calls fail visibly (ruling H2); it never
falls back to the old stack.

## Build

`build-kandelo-gl.sh` runs `crates/kandelo-gl/build-archive.sh --out` with
Cargo's target directory in the resolver's work directory, so nothing in
the checkout is written. That script remaps source and target paths, so
the bytes do not depend on where the work directory is, and checks that the
archive defines exactly the entry points of the Khronos headers. wasm32
only (slice 2 ruling S3). The cache key covers the driver's whole Cargo
closure through the `cargo:kandelo-gl` input, plus the build script, the
target spec and the root `Cargo.toml` and `Cargo.lock`, so a stale archive
cannot be served.

```sh
scripts/dev-shell.sh cargo run -p xtask --target aarch64-apple-darwin --quiet -- build-deps --arch=wasm32 resolve kandelo-gl
```

No man pages: the package ships no command.
