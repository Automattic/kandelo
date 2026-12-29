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
`host/node/test/old-gl-refusal.test.ts` runs this binary to show that such a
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

## `whole-stack-continuations.wasm`, `whole-stack-continuations-without-fork.wasm`

Program ABI 56 binaries that suspend the SDK's guest-local continuations and
resume them on demand through the interfaces that came before
`kandelo.continuation-resume.v2`: `__kandelo_continuation_sites_v1` of
`kandelo.fork-resume.v1`, and `kandelo.continuation-resume.v1`. Their resume
maps ask for code that brings back every saved function at once.
`host/test/local-continuation.test.ts` and
`apps/browser-demos/test/fork-on-demand-resume.spec.ts` run them to show that
hosts still generate that code.

- Sources: `host/test/fixtures/local-continuation-references.cpp` and
  `host/test/fixtures/local-continuation-references-without-fork.cpp`, with
  the provider in `sdk/kandelo/continuation`, at commit
  `8ed0723528e4f7ed7e3eae86d967a6c1680f5828` (pull request #2204).
- Commands, from the repository root at that commit, for each `SOURCE` and
  `OUTPUT`:

  ```sh
  scripts/dev-shell.sh bash -c '
    bash sdk/kandelo/continuation/build-archive.sh --out /tmp/continuation.a
    sdk/bin/wasm32posix-c++ -nostdlib++ -fwasm-exceptions -O2 -pthread \
      -Isdk/kandelo/continuation SOURCE /tmp/continuation.a -o /tmp/linked.wasm
    bash scripts/run-wasm-fork-instrument.sh /tmp/linked.wasm -o OUTPUT
    cargo xtask stamp-abi-contract OUTPUT'
  ```

- sha256: `55266fe8a98cf86eec7b26852b4f403067d094d13be7877a32fb482dd5e3130f`
  (99,909 bytes) and
  `28f6a084a4e1a5e6bfde2d721987304af58be030af6e77d11ac5acb7f35925fe`
  (90,482 bytes). A second build at the same commit gave the same hashes.

## `frame-continuations.wasm`

A program ABI 56 binary that suspends the SDK's guest-local continuations and
resumes them through `kandelo.continuation-resume.v2`, the interface before
continuations could suspend inside side modules. The same tests run it.

- Source: `host/test/fixtures/local-continuation-references.cpp`, with the
  provider in `sdk/kandelo/continuation`, at commit
  `fd804d4ba02bc656afa553034a3f0a393416175c`.
- Commands: those of `whole-stack-continuations.wasm`, at that commit, with
  `CARGO_TARGET_DIR` set to any directory for `build-archive.sh`.
- sha256: `39161baf4c52291fbbb5b02dfd192bcdc10609614cbfeeb8ea1dcd43e3d18be3`
  (100,351 bytes). A second build at the same commit gave the same hash.

## `whole-stack-continuations.grouped.wasm`, `whole-stack-continuations-without-fork.grouped.wasm`, `frame-continuations.grouped.wasm`

The three programs above as packages shipped them for memory groups. Their
resume maps have version 6. The SDK translator refuses such programs today,
so only copies that it translated earlier exist.
`host/test/local-continuation.test.ts` runs them in a memory group.

- Command, from the repository root at commit
  `70e57b2ae1c15c3825f2b6d440001373029bb314`, for each `NAME`:

  ```sh
  scripts/dev-shell.sh sdk/bin/wasm32posix-shared-memory \
    host/test/fixtures/frozen/NAME.wasm \
    -o host/test/fixtures/frozen/NAME.grouped.wasm
  ```

- sha256, in the order of the title:
  `c0b481415dd3c710f342faff271139483ab05428e9e0ff6d3482505b748c19ad`
  (130,699 bytes),
  `03c046adf8433f1839c856598a90cd0ab561ad5768db5f68bfd60fe827b3d07a`
  (121,107 bytes) and
  `4810323da007b66ff369888a68d124c997b7942f7d6179ce20274647995b26ae`
  (131,217 bytes). A second run at the same commit gave the same hashes.
