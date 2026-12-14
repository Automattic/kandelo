# Optional D compiler bundle

This recipe stages the [`ldc`](../ldc/README.md) package's output, LDC
1.43.0 with its guest-built DRuntime and Phobos and DUB 1.43.0, as `d.zip`,
one archive rooted for a lazy mount at `/usr`:

| Path | Contents |
|---|---|
| `bin/ldc2`, `bin/dub` | The compiler and package manager |
| `bin/ldc2.conf` | Target configuration; LDC reads it beside the compiler |
| `libexec/kandelo-d-link` | The linker entry point `ldc2.conf` names |
| `include/d/{druntime,phobos,ldc}` | D imports |
| `lib/d/` | `libdruntime-ldc.a` and `libphobos2-ldc.a`, built inside Kandelo; `libkandelo-continuation.a` and `kandelo-abi.o` |
| `share/man/man1/dub*.1` | DUB's pages; LDC ships none |
| `share/licenses/{ldc,phobos,dub}/` | Upstream licenses; LLVM's license is `ldc/LLVM-LICENSE.TXT` |

`ldc2.conf` and `kandelo-d-link` use `/usr` paths, so the archive works only
at that mount point. A guest also needs the Kandelo C/C++ SDK
(`kandelo-sdk-browser-bundle`) and `wasm-fork-instrument` on `PATH`; the
archive does not carry them.

It is not included in the standard shell or selected by automatic local
builds, including `local-build --all`. Build it explicitly through the normal
resolver, which builds the `ldc` package first:

```sh
scripts/agent-job start -- bash .agents/skills/porting-software-to-kandelo/scripts/build-package.sh d-browser-bundle
```

The `ldc` package owns the in-guest DRuntime and Phobos build; its
[README](../ldc/README.md#why-druntime-and-phobos-are-built-inside-kandelo-in-this-package)
explains why. This recipe only stages files and checks the programs' fork
and ABI contracts.

## Validation

`sdk/d/test/guest-dub.ts` (Node) and
`apps/browser-demos/test/d-guest-dub.spec.ts` (Chromium, Firefox, WebKit)
accept `d.zip`. They mount it at `/usr` as a lazy archive and run LDC and
DUB in the guest: the binary128 compile-time check, then DUB fetching,
building, testing and running a project. See
[sdk/d/README.md](../../../sdk/d/README.md#dub-and-ldc-inside-a-guest).
