# golang.org/x/sys for Kandelo

`patches/` adds `GOOS=kandelo GOARCH=wasm32` to the `golang.org/x/sys`
release named in `upstream.env`. Patch 0001 teaches upstream's generators
about Kandelo, and patch 0002 adds the port they run on. Each patch's
header gives its purpose and exit condition.

The `z*_kandelo_wasm32.go` files are not checked in. Go package recipes
generate them at build time with `scripts/kandelo-go-package.sh`, which
runs upstream's `mkall.sh` against the Kandelo sysroot. See
[Port Go dependencies](../../../docs/go.md#port-go-dependencies).

## Update the port

1. Check out the new x/sys release and apply `patches/` to it.
2. Resolve conflicts. Compare `syscall_kandelo.go` with upstream changes to
   `syscall_linux.go`, and check each `//sys` line against the kernel's
   dispatch in `crates/kernel/src/wasm_api.rs`. Arguments the kernel reads
   as whole or split 64-bit words are listed in
   `crates/shared/src/channel_scalar.rs`.
3. Generate the files with `GOOS=kandelo GOARCH=wasm32 ./mkall.sh`, using
   Kandelo's Go toolchain, `CC=wasm32-kandelo-cc`, and a `GORUN` that runs a
   program in a Kandelo kernel. Build the package for kandelo/wasm32.
4. Regenerate `patches/` from the result. Update `upstream.env` and the
   `x_sys` Git input of every recipe that uses the port.
