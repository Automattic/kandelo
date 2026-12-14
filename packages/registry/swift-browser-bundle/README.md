# Optional Swift compiler bundle

This recipe stages the [`swift`](../swift/README.md) package's compiler,
standard library and licenses as `swift.zip`, one archive rooted for a lazy
mount at `/usr`:

| Path | Contents |
|---|---|
| `bin/swift-frontend` | The compiler |
| `lib/swift/` | Swift modules for `kandelo/wasm32`, SwiftShims and Clang's builtin headers |
| `lib/swift_static/kandelo/` | The static runtime and standard library, `swiftrt.o` and `static-executable-args.lnk` |
| `share/swift/swiftc-target.args` | The C SDK target flags every Swift compile for Kandelo passes |
| `share/licenses/{swift,cmark}/` | Upstream licenses; Swift's LLVM license is `swift/LLVM-LICENSE.TXT` |

It is not included in the standard shell or selected by automatic local
builds, including `local-build --all`. Build it explicitly through the normal
resolver, which builds the `swift` package first (about an hour):

```sh
scripts/agent-job start -- bash .agents/skills/porting-software-to-kandelo/scripts/build-package.sh swift-browser-bundle
```

A guest also needs the Kandelo C/C++ SDK (`kandelo-sdk-browser-bundle`) and
`wasm-fork-instrument` on `PATH`; the archive does not carry them.

## Validation

`sdk/swift/test/guest-swift.ts` (Node.js) and
`apps/browser-demos/test/swift-in-guest.spec.ts` (Chromium, Firefox and
WebKit) take `swift.zip`, mount it at `/usr` as a lazy archive and compile,
link and run `sdk/swift/test/posix.swift` in the guest. See
[`sdk/swift/README.md`](../../../sdk/swift/README.md#the-compiler-inside-a-guest).
