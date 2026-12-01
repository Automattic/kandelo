# ScummVM with static engines

This explicit variant uses the same source, target libraries, portability
patches and fourteen engines as `scummvm`, including SCUMM v7/v8. It selects
upstream's static engine configuration. The ordinary package continues using
lazy engine plugins. Grouped dynamic side modules are currently unsupported;
this variant does not add that missing runtime behavior.

The command is `scummvm-static`; GUI data lives in
`/usr/share/scummvm-static` so both package forms can coexist. The
`scummvm-static-play GAME` image command downloads and verifies the existing
freeware catalog through guest curl and unzip. Game data is separate from
the package. Static linking increases the executable download, compiled code
and initial image allocation; cross-browser gameplay and resource costs must
be measured before promotion.

## GL driver

Since Rust GPU slice 6 (rulings H1 and H7), the engine's GL is the Rust
driver, `kandelo-gl`, and this is the build the ScummVM computer runs. The
plugin `scummvm` package stays an ordinary, old-stack program. Both share
`../scummvm/build-scummvm.sh`, which this package must not change (it is the
plugin package's input), so the driver comes in through the sysroot that
recipe already honors: `build-scummvm-static.sh` prepares
`scripts/kandelo-gl-sysroot.sh`'s private sysroot under `gl/` in its work
root and hands it over as `WASM_POSIX_SYSROOT`; `build-scummvm.sh` seeds its
own private sysroot (with libcxx) from it under `build/`, since a seed must
lie outside the work root it projects into. The build then checks that the
engine's one GPU import is `kandelo.kgpu.v2`
(`scripts/check-kgpu-gl-imports.py`).

The engine therefore draws only as a memory-group member on a kgpu display
machine (its grouped output, `scummvm-static-shared`). Its ordinary
output fails `eglInitialize` with the driver's diagnostic (ruling H2). A
grouped engine inside Sway or Cage, which are not display machines until
slice 7, is expected to fail too; that has not been observed yet, and the
desktop checks are marked expected failures.
