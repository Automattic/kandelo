# cmake

CMake 4.5.0 for Kandelo: `cmake`, `ctest` and `cpack`, cross-compiled with
the build machine's CMake and the SDK. `cmake-data.zip` holds what they read
at run time: `share/cmake-4.5` (Modules, Templates, ...), CMake's
`share/aclocal/cmake.m4` and the license files under `share/doc/cmake-4.5`.
The shell installs the programs as lazy files and the archive as a lazy
archive at `/usr/`; the build image holds them resident
(`images/vfs/manifests/shell/shell.kandelo-manifest`). Their manual pages are `cmake-docs`.

## Platform identity

Inside Kandelo, `uname` reports the sysname `Kandelo`, which CMake takes
as `CMAKE_SYSTEM_NAME`: the name cross builds already use (`sdk/cmake/`).
Upstream CMake has no platform module for it and would fall back to
generic defaults, which give shared libraries no soname and programs no run
path.
`patches/0001-kandelo-platform.patch` takes `CMAKE_SYSTEM_PROCESSOR` from
`uname -m` (`wasm32`) and adds `Modules/Platform/Kandelo.cmake` for native
builds:

- Shared libraries have sonames, and programs run paths, as on other Unix
  systems. `add_library(MODULE)` builds a side module, `lib<name>.so`, that
  `dlopen` loads.
- `cmake --install` replaces the build tree's run path in a program. CMake
  edits run paths only in formats it knows (ELF, Mach-O, XCOFF), so the patch
  adds Wasm. The linker puts the path in the `kandelo_dynlink` data segment
  (`docs/program-extensions.md`).
  It reads a file in pieces: LLVM's `libMLIR` is 279 MB.
- `ENABLE_EXPORTS` on an executable adds `-Wl,--export-dynamic`
  (`CMAKE_EXE_EXPORTS_<LANG>_FLAG`), which exports its symbols, and the
  libc functions it links, to the modules it loads (see "Plugin modules"
  in `docs/sdk-guide.md`).
- `CMAKE_DL_LIBS` is empty: `dlopen` is in libc. The SDK links its loader
  into any program that calls it.
- `UNIX` is set and the usual Unix search prefixes (`/usr/local`, `/usr`)
  apply.
- Executables have no suffix, as the guest `cc` writes them.

Kandelo is not Linux, and CMake does not say it is. `CMAKE_SYSTEM_NAME` is
`Kandelo`; projects that branch on `Linux` take their generic Unix path.

## Bundled and system libraries

Kandelo packages provide zlib, Expat, JsonCpp and libcurl (built with
OpenSSL and the CA bundle at `/etc/ssl/certs/ca-certificates.crt`), which
`file(DOWNLOAD)`, `FetchContent` and `ctest_submit()` use. CMake builds its
bundled libuv, libarchive, liblzma, bzip2, zstd and RHash; the `libzstd`
package decompresses only, and `cpack` compresses.

Downloads need a machine with a network. With the Node host's TCP network
enabled (`enableTcpNetwork`), `file(DOWNLOAD)` fetches `http://` and
`https://` URLs; without it, name lookup fails and CMake reports
`6;"Could not resolve hostname"`, the truthful answer for a machine with
no network. `runGuestBuild`, which the guest tests use, runs builds
without a network.

libuv has no Kandelo platform upstream. `patches/0002-cmlibuv-kandelo-posix-backend.patch`
builds it with libuv's portable POSIX backend, as on QNX and Cygwin:
`poll(2)` for the event loop, `clock_gettime(2)` for time,
`/proc/self/exe` for `uv_exepath()`, no file-system events and no process
titles. Child processes are started with `fork()` and `execvp()`, so the
three programs are fork-instrumented.

## Not built

`ccmake` (needs curses forms), `cmake-gui` (Qt) and the debugger
(`cmake --debugger`, which uses cppdap) are not built, and their pages are
not shipped.
