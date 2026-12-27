# Kandelo guest SDK

The Rust `kandelo-cc` driver is installed in `/usr/bin` by the
`kandelo-sdk` package, with command-name symlinks for the SDK tools.

They assume the compiler package installs LLVM tools here:

```text
/usr/lib/llvm/bin/clang
/usr/lib/llvm/bin/clang++
/usr/lib/llvm/bin/wasm-ld
/usr/lib/llvm/bin/llvm-ar
/usr/lib/llvm/bin/llvm-ranlib
/usr/lib/llvm/bin/llvm-nm
```

and SDK data here:

```text
/usr/include                              the sysroot's headers
/usr/lib                                  the sysroot's libraries
/usr/lib/kandelo/wasm32posix/glue
/usr/lib/kandelo/wasm32posix/config.site
```

The wasm32 sysroot is `/usr`, where a Unix system keeps its C library, so
build systems that search `/usr/include` and `/usr/lib` find it. The
overrides name the same directories as the host SDK's:

```sh
WASM_POSIX_LLVM_DIR=/usr/lib/llvm/bin
WASM_POSIX_SYSROOT=/usr
WASM_POSIX_GLUE_DIR=/usr/lib/kandelo/wasm32posix/glue
```

The driver shares argument handling with the build-machine SDK. Its guest
resource discovery uses these installed paths; the filesystem layout follows
[the image policy](../../docs/filesystem-layout.md).
