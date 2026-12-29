# sdl2-demo

The SDL2 GLSL playground, the program of the shell image's SDL2 computer
(`/usr/bin/sdl2`, a lazy file): a gap-buffer editor beside a GLES2
fragment shader drawn on `/dev/dri/card0` through SDL2's KMSDRM backend,
with a chip synth on `/dev/dsp`. The sources stay in `programs/sdl2/`, so
`scripts/build-programs.sh` keeps building the local test fixture; this
package is the registry owner of the browser app's artifact
(`build-sdl2-demo.sh`).

## The GL driver

Since Rust GPU slice 6 (ruling H1) the program and libSDL2 link `-lEGL
-lGLESv2` from the Rust driver (`crates/kandelo-gl`), which the SDK sysroot
installs under both names since slice 8 (ruling F16). The `sdl2` library
itself links no GL and is unchanged. `scripts/check-kgpu-gl-imports.py`
checks the linked program.

## Outputs

- `sdl2` (`sdl2.wasm`): the ordinary program.
- `sdl2-shared` (`sdl2-shared.zip`): its memory-group program
  (`shared_memory_from = "sdl2"`, fork instrumentation disabled).

The SDL2 computer is a kgpu display machine and runs the grouped program.
Outside a memory group the ordinary output's EGL initialization fails with
one `kandelo-gl` diagnostic (ruling H2). Evidence:
`host/node/test/kgpu-demos.test.ts`, `host/node/test/sdl2.test.ts` and
`apps/browser-demos/test/kandelo-kgpu-demos.spec.ts`.

No man pages: the program is a demo with no options.
