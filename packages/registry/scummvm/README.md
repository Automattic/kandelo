# ScummVM

ScummVM 2026.3.0 with the SCUMM engine (including SCUMM v7/v8) and the
engine of every freeware game the ScummVM computer can fetch, each built as
a plugin (`/usr/lib/scummvm/lib<engine>.so`) that ScummVM `dlopen`s only
when a game needs it (upstream's `UNCACHED_PLUGINS` mode), so a computer
downloads the program plus the one engine of the game it plays. See
`docs/browser-support.md`, "ScummVM demo", for the computer.

## GL driver and grouped execution

The engine's GL is the Rust driver, `crates/kandelo-gl` (Rust GPU slice 6
ruling H1; this package since slice 7 Task 9), which the SDK sysroot
installs as `libEGL.a` and `libGLESv2.a` (slice 8, ruling F16).
`build-scummvm.sh` links it by name and checks that the
program's one GPU import is `kandelo.kgpu.v2`
(`scripts/check-kgpu-gl-imports.py`). The program therefore draws only as a
memory-group member on a kgpu display computer, through its grouped output
`scummvm-shared`; the ordinary output fails `eglInitialize` with the
driver's diagnostic.

A grouped ScummVM loads each engine plugin through its grouped variant,
which the package resolver derives from the plugin
(`lib/scummvm/lib<engine>-shared.zip`, installed at the plugin's content
address; `docs/shared-memory-groups.md`, "Side modules"). The plugins
resolve their libc, libc++ and GL calls against the program, which links
with `--export-all` and provides every plugin import through its dynamic
symbol index (the recipe checks the match with
`cargo xtask side-module-imports --missing`).

The static-engine build, `scummvm-static`, existed while grouped side
modules were unsupported. It was retired in slice 7 Task 9.

## Data

The package declares the launcher's GUI data and the engine data files the
packaged engines read at startup (`drascula.dat`, `lure.dat`, `queen.tbl`,
`sky.cpt`, `got.gfx`, `got.aud`, and WAGE's `macgui.dat` and
`classicmacfonts.dat`). Game data is never packaged.
