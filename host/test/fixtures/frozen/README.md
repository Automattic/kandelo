# Frozen fixtures

These are built guest programs kept byte for byte. They stand for binaries
built before a platform change, which users may still hold. Never rebuild,
restamp or replace one. Each entry names its source, the commit it was built
at, the command and the sha256 of the frozen file, and the test that loads it
checks that hash.

## `old-stack-gl-context.wasm`

A program ABI 56 binary that uses the old GL stack: the SDK sysroot's C
`libEGL`/`libGLESv2`, which spoke the `GLIO_*` ioctls on `/dev/dri/card0`.
The Rust GPU switch deleted that stack, and the kernel answers every
old-stack GL request with `ENODEV` and one kmsg line per process.
`host/test/old-gl-refusal.test.ts` runs this binary to show that such a
program fails cleanly: no hang, no kernel fault, no fake success.

- Source: `host/test/fixtures/old-stack-gl-context.c` at commit
  `e5e1925321f663325883541d5dc608b06ae52cba`. The switch deletes the source
  and the stubs it linked; read them at that commit.
- Sysroot archives linked (sha256): `libEGL.a`
  `155bcb2bfc33d859d2bf70301feffa1f0a3f92040f0b46e47f058e387aeaf898`,
  `libGLESv2.a`
  `4dd5aec6d292a85697b1ca0a13b5275f0d52d0a612926f9cb5f3374e95b70829`,
  `libgbm.a`
  `4e596793fc71f9a9d5282dff095c8b05577ae13c80d97e0f8c39366ccb7de312`,
  `libdrm.a`
  `364e1c75be58002531be50842f60f7aa1a8a50dff1b368cc3d4ca5709029ecf8`.
- Command, from the repository root at that commit:

  ```sh
  scripts/dev-shell.sh bash -c 'sdk/bin/wasm32posix-cc \
    host/test/fixtures/old-stack-gl-context.c -O2 \
    -lEGL -lGLESv2 -lgbm -ldrm \
    -o host/test/fixtures/frozen/old-stack-gl-context.wasm'
  ```

  The SDK stamps the ABI 56 contract; `cargo xtask stamp-abi-contract`
  reports it already current.
- sha256: `19bd6c11c062ffd11ca00c3db31b1c2af8143c0aac69408bcf82484154ac7f91`
  (97,100 bytes). A second build at the same commit gave the same hash.
