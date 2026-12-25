# Linked shared libraries: decisions to review

Companion to [the design and measurements](2026-12-24-linked-shared-libraries.md).
The maintainer approved steps 2 to 4 on 2026-12-24 and asked for every
decision to be recorded here for a joint review. Each entry says what was
chosen, why, what it costs, and what changing it later would take.

Status: **open** entries wait for the review; **settled** entries were
confirmed by the maintainer.

## Answers assumed from the step 1 report

The report asked two design questions. The approval did not answer them
separately, so the recommended answer was used for both.

### D1. libc stays inside each program (open)

- **Chosen:** no shared libc. A library imports libc functions from the program.
- **Why:** libc owns the syscall channel, the heap and start-up, which must
  exist before any library can be opened.
- **Cost:** a library update that needs a libc function the program lacks
  stops the program at start with a message until it is relinked.
- **To change:** a shared libc can be added without changing the file format.

### D2. A library uses its own ordinary functions and variables (open)

- **Chosen:** a library is linked with `-Bsymbolic`, so where it takes the
  address of one of its functions, or uses one of its variables, it gets its
  own. Weak data, which is how C++ emits type information, vtables and inline
  static variables, is the exception: it is one object per process.
- **Why:** without the option, each such address is an import to bind in every
  process, which raised loading time by 60-140% at 10,000 functions. A program
  also cannot take over a library's function by using the same name.
- **Calls do not depend on the option.** wasm-ld always makes a library's call
  to its own ordinary function direct, and always imports a weak function that
  the library exports. The loader looks in the program first, so a program can
  replace a library's weak function. libc++ defines `operator new` and
  `operator delete` this way.
- **Cost:** no `LD_PRELOAD`-style replacement of the ordinary functions a
  library calls internally. A library that takes the address of a weak
  function, C++ inline functions included, gets its own copy, even when its
  calls go to the program's.
- **Why weak data is the exception:** a test showed that the program did not
  recognize an exception whose type is a template defined in both modules.
- **To change:** relinking a library without the option makes addresses and
  variables replaceable; programs are unaffected. Replacing ordinary functions
  in calls as well needs a change to wasm-ld.

## Step 2

### D3. Six stacked pull requests (open)

- **Chosen:** sharing for `dlopen` first, then linking programs, zlib as the real
  test, C++ libraries, memory groups, and images that find the libraries their
  programs name.
- **Why:** each part can be reviewed and tested alone, and the first is useful
  without the rest.

### D4. A new loader interface, `kandelo.loader.v3` (open)

- **Chosen:** new programs import v3. Hosts keep serving v1 and v2.
- **Why:** an older host would start a program linked against libraries and
  then fail at its first fork. With v3 it refuses the program at launch.
- **Alternative:** add the two requests to v2, as `REASON` and `TLS_BASE` were.
  Less code, but the failure on an older host would come late.
- **Cost:** a third supported loader version in the host.

  Existing v1 and v2 programs keep working but do not share compiled modules.

### D5. libc learns a file's version through `fcntl` (open)

- **Chosen:** a private `fcntl` command returns the kernel's content version of
  an open file. libc uses it to name a compiled library.
- **Why:** only the kernel knows which content a descriptor refers to, and
  `fcntl` already crosses every syscall path without new marshalling.
- **Alternative:** a new syscall number.

### D6. Only files everyone can read are shared (open)

- **Chosen:** the version of a file without read permission for others is
  reported as unknown, so each process compiles such a library itself.
- **Why:** versions are small numbers. A process could guess the version of a
  library it may not read and map its code.
- **Limit:** a readable file inside a private directory is not covered.

### D13. The kernel worker checks what a process says it compiled (open)

- **Chosen:** a process that compiles a library reports the module with the
  file's path. The kernel worker reads that file itself, compares SHA-256
  digests and only then gives the module to other programs.
- **Why:** the program supplies the bytes and the name. Without the check, any
  program could make every other user's programs run its code.
- **Cost:** one extra read of each new library, once per version.
- **Alternative:** compile again in the kernel worker, which needs no digest
  but compiles each such library twice.

### D25. In Safari, a shared library finds each thread's channel by an import (open)

- **Background:** since #2188, WebKit runs guest code with added checks, so that a
  killed program that is computing stops. A library's checks held the address of
  one thread's channel, so its module could not be shared.
- **Chosen:** a shared library's checks import that address. The rewriter offered
  this form for fork resume code, but not for a module with global variables of
  its own, which most libraries have. It now supports them. One module then
  serves every thread of every program.
- **Tested:** programs that compute in a shared library are killed, for a library
  opened with `dlopen` and for one the program was linked against.

### D14. New programs receive every compiled library, not only their own (open)

- **Chosen:** a program that can load libraries gets all live modules at launch.
- **Why:** what it will `dlopen` is not known. With 30 libraries live, a small
  program's launch time did not change on Node, Chromium, Firefox or WebKit.
- **To change:** remember per program which libraries it used.

### D7. All libraries are bound before any constructor runs (open)

- **Chosen:** libc maps every library, binds the program and the libraries, and
  only then runs constructors, dependencies first. This is what the report
  proposed.
- **History:** the first version finished each library before mapping the next.
  A review showed what that broke: a library constructor could not call a
  program function that uses a later library, and a thread started by a
  constructor kept null addresses of later libraries for its whole life.
- **Start-up runs as a constructor of the program,** after the C++ library's own
  initializers, because the C++ library is inside the program. Before, a
  library constructor that used `std::cout` crashed.
- **Not changed:** `dlopen` still finishes each library before the next, and
  dependency cycles are refused.
- **Known limit:** if two libraries define the same C++ inline variable and the
  program only declares it, the program can see a different copy than they do.

### D8. No type hash in the symbol index (open)

- **Differs from the report,** which proposed comparing function types at start.
- **Why:** the engine already checks the type at every such call and traps, so
  a mismatch cannot corrupt memory. Other systems check nothing here.
- **Cost:** a changed function type is reported at the call, not at start.

### D9. Relocations are split into several functions, not a table (open)

- **Differs from the report,** which proposed a table applied by a loop.
- **Why:** the build limit is on the size of one function. Splitting removes it
  with a few lines in the linker. A table would sit in every process's memory
  (about 700 KB for 90,000 pointers), while code is shared.
- **Cost:** V8 still compiles that code the first time (13-17 ms at 90,000).

### D10. One SDK option builds libraries that programs can link against (open)

- **Chosen:** `-fkandelo-shared-libraries`, given in the library package's `CC`.
  It compiles with `-fPIC` and Unix default visibility, and links `-shared`
  outputs with a soname, `-Bsymbolic` and only default-visibility symbols.
- **Why:** these settings only work together, and the package's build files need
  no change.
- **Changed by D22:** programs do not need the option.
- **Proposed change (2026-12-25):** plain `-fPIC` and `-shared` build a library
  that programs can link against too, as on macOS, Linux and the BSDs, so a
  project's own build files work unchanged. The option then only adds
  `-Bsymbolic`, which no Unix linker does unasked, and drops the Wasm exports,
  which programs with loader version 1 or 2 need.

### D22. Each library declares its default, and programs can override it (settled)

- **From the maintainer (2026-12-24):** a library's package should be able to say
  that linking with it is shared by default. Packages that depend on it then
  follow without changes. A package can override the default for one library or
  for all of its libraries, in either direction.
- **Which setting wins,** most specific first: the program's choice for that
  library, the program's choice for all libraries, the library's default,
  static.
- **Why it is better than the first version,** which asked every program to opt
  in: whoever ports the library decides once, and nobody else has to act.
- **A library does not know its users,** and nothing in its package or file lists
  them (maintainer, 2026-12-24). The default is the porter's judgment. Size and
  likely usage are clues for it, not inputs the build system reads.
- **Guidance for porters** goes into the package guide and the porting skill, for
  new ports and for looking again at existing ones. It gives hints, not rules:
  - lean towards shared for a large library (sharing broke even at about 10,000
    functions) that several programs are likely to run with at the same time;
  - lean towards static for a small library, or one that usually has a single
    running user;
  - expect a cost for programs that fork often, start often, or make very many
    tiny calls into the library;
  - measure when it is close, and write the reason next to the setting.
- **What it needs:**
  - the default recorded in the library file itself, so that it also holds for
    links outside the package system and inside Kandelo;
  - images that include the shared libraries their programs name, found from the
    programs themselves. Otherwise a new default would leave programs without
    their library;
  - `-fPIC` for program files that read a library's variables. A library can
    pass that on in its pkg-config `Cflags`. Checked: a program that only calls
    functions links without it.
- **How it is spelled:** `-fkandelo-link-default=shared` when linking the library;
  `-fkandelo-link=static` or `-fkandelo-link=gtk-3:static` when linking a
  program. `-static`, `-Wl,-Bstatic` and `-Wl,-Bdynamic` keep their usual
  meaning.
- **The linker decides,** so the choice also holds for a library that CMake or
  Meson passes as a path. Those tools prefer the `.so` file when both exist,
  which would otherwise ignore a static default.
- **Plugins are never candidates.** Only a `.so` built with the option of D10
  records a default.

### D24. Images take shared libraries from what the programs name (open)

- **Chosen:** the resolver reads the library names that the linker records in the
  built programs and libraries, and adds those libraries to the image. The
  library's package only says where it is installed (`[[side_modules]]`).
- **Why:** when a library's default changes, images follow without an edit.
- **A build fails** when a program names a library that no package in its
  dependency closure installs, instead of the program failing at start.
- **Limit:** no real library uses this yet, so unit tests cover the discovery
  and no image has been built with it.
- **Alternative:** list such libraries in `runtime_libraries`, as for `dlopen`.
  Every program's package would have to follow a library's default.

### D11. Run paths work for programs only (open)

- **Chosen:** `-rpath` is honoured for programs linked against a shared library. A
  library's own dependencies are searched in its directory first, then the
  default directories.
- **Why:** installed packages use `/usr/lib`; a program run path covers
  running from a build tree.

### D15. Libraries stay compiled for 30 seconds after their last user (open)

- **Chosen:** the retention window programs already have, with its own limit of
  128 MiB of Wasm bytes, so libraries never push programs out.

### D17. zlib is the real library of step 3 (open)

- **Chosen:** zlib 1.3.1, built by its unmodified `configure` and Makefile, with
  its own two test programs. The package is test-only and no image uses it.
- **Why:** it is small, its build already links two programs against the shared
  library, and it needed no patch. Shipped programs keep the static zlib,
  because sharing 128 functions would only cost time.
- **What it found in the SDK:** `.lo` objects were not recognized, a `-Wl,`
  argument holding both `-soname` and `--version-script` was mishandled, and
  `-lc` would have put a second libc into the library.

### D18. Libraries are not run through wasm-opt (open)

- **Chosen:** the driver skips its post-link `wasm-opt` for libraries built with
  the option, as it does for programs that fork.
- **Why:** `wasm-opt` inlines the function that computes a library's own
  addresses. The fork instrumenter then cannot find it, and every address was
  wrong in new threads.
- **Cost:** 5% more code for zlib. The generated benchmark library grew by 30%,
  partly because `wasm-opt` had removed functions that nothing calls.

### D19. The C++ runtime stays in the program (open)

- **Chosen:** a C++ library links only `libunwind-module.a`, one small object
  that the `libcxx` package now ships. The rest comes from the program.
- **Why:** one runtime is what makes exceptions work across modules, and the
  object must match the compiler's version.
- **Cost:** the new `libcxx` revision rebuilds every C++ package. The SDK inside
  Kandelo does not carry the object yet.

### D20. A library's dependencies are searched like a program's (open)

- **Chosen:** after its own directory, a library's dependency is looked for in
  `LD_LIBRARY_PATH`, the program's run path and the default directories.
- **Changes `dlopen` too:** the default order was `/lib`, `/usr/lib`,
  `/usr/local/lib`, and `LD_LIBRARY_PATH` was ignored.

## Step 4

### D21. The kernel worker compiles libraries for memory groups itself (open)

- **Chosen:** a program in a group that opens a library with `dlopen` only names
  the file. The kernel worker finds, checks and compiles the translation for
  later programs.
- **Why:** checking a reported module would need the same reads and the same
  scan, and the library is already compiled for the running program.
- **Cost:** the first `dlopen` of a library in a group compiles it twice. A
  library that a program was linked against is compiled once.

### D23. Read-only library data is not shared (open)

- **Chosen:** each process keeps its own copy, in groups too.
- **Why:** the gain is small. Current static builds of Waybar and SFWBar carry
  about 6 MB of read-only data each, while sharing code saved 130-440 MiB with
  four programs. Ordinary processes cannot share it at all, because each has
  its own memory.
- **What it would take in a group:** the loader would have to place the data on
  its own pages, the kernel would have to map them read-only into each process,
  and a library would need the same address in every process, because the data
  contains pointers.
- **When to look again:** when GTK itself is shared and its data can be measured.

### D16. Partial builds and spot tests before review (settled)

- **From the maintainer (2026-12-24):** build only what the change needs and spot
  test it. The pull requests' checks do not run guest, browser or conformance
  tests either. Those belong to the daily validation of `develop`.
- **Cost:** programs that ship today, such as Waybar or MariaDB, were not run
  with this change before the pull requests opened.

### D12. The loading-time diagnostics are removed (open)

- **Why:** they cost code in every process. The benchmark keeps the start,
  fork, memory and call measurements; the breakdown is recorded in the report.
