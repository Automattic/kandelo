# Optional Swift compiler

This recipe builds the in-guest Swift compiler: `swift-frontend` 6.4.2 and
the Swift standard library for `wasm32-unknown-kandelo-musl`. It is not
included in the standard shell or selected by automatic local builds,
including `local-build --all`.

Build it explicitly through the normal resolver:

```sh
scripts/agent-job start -- bash .agents/skills/porting-software-to-kandelo/scripts/build-package.sh swift-browser-bundle
```

The build compiles two LLVM and Clang trees and two Swift compilers, so
use a job runner: it took about an hour on a 14-core ARM64 Mac. Its work
directory, in the package cache, peaks at about 10 GiB.
`KANDELO_SWIFT_BUILD_JOBS` sets the parallelism (default 8). It has run on
macOS only; the Nix bootstrap compiler exists for every supported system.

## Output

The output is `swift.zip`, one archive rooted to be mounted at `/usr`:

| Path | Contents |
|---|---|
| `bin/swift-frontend` | The compiler, fork-instrumented and ABI-stamped |
| `lib/swift/` | Swift modules for `kandelo/wasm32`, SwiftShims and Clang's builtin headers |
| `lib/swift_static/kandelo/` | The static runtime and standard library, `swiftrt.o` and `static-executable-args.lnk` |
| `share/swift/swiftc-target.args` | The C SDK target flags every Swift compile for Kandelo passes |
| `share/licenses/{swift,llvm,cmark}/` | Upstream licenses |

The archive carries no driver (`swiftc`): compiles run `swift-frontend
-frontend -c` and links run the guest `wasm32posix-cc`, as
[`sdk/swift/README.md`](../../../sdk/swift/README.md#the-compiler-inside-a-guest)
shows. A guest also needs the Kandelo C/C++ SDK
(`kandelo-sdk-browser-bundle`) and `wasm-fork-instrument` on `PATH`. The
archive does not carry them. Upstream ships no manual page for
`swift-frontend`, so the archive has none. `swift-frontend` carries the
program ABI contract it was built for; rebuild the bundle with the kernel it
runs on.

## Build steps

Every source is a declared, pinned tag archive: `swift` is the primary
source, and Swift's forks of `llvm-project` and `cmark` are the
`swift-llvm-project-source` and `swift-cmark-source` packages. The recipe:

1. Applies the Kandelo patches with `sdk/swift/apply-patches.sh`.
2. Realizes the flake's `swift-bootstrap` package, Swift 6.4.2 from Nix.
   Swift's compiler is partly written in Swift, so building it needs an
   existing Swift compiler. Nix is not a dev-shell tool;
   `scripts/dev-shell.sh` exports the Nix that entered the shell as
   `KANDELO_NIX_BIN`, and `flake.nix` and `flake.lock` are build inputs.
   Nothing from the bootstrap compiler is shipped.
3. Builds the patched compiler for the build machine with
   `sdk/swift/build-host.sh`: Swift's LLVM and Clang libraries with the dev
   shell's C++ compiler, then `swift-frontend` with the bootstrap compiler
   compiling its Swift-written parts.
4. Cross-builds LLVM, Clang, cmark, `swift-frontend` and the standard
   library for the guest with `sdk/swift/build-guest.sh`, which
   fork-instruments and stamps the compiler and writes `swift.zip`.

## Validation

`sdk/swift/test/guest-swift.ts` (Node.js) and
`apps/browser-demos/test/swift-in-guest.spec.ts` (Chromium, Firefox and
WebKit) take `swift.zip`, mount it at `/usr` as a lazy archive and compile,
link and run `sdk/swift/test/posix.swift` in the guest. See
[`sdk/swift/README.md`](../../../sdk/swift/README.md#the-compiler-inside-a-guest).
