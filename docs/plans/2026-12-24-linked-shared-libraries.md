# Programs linked against shared libraries: prototype, measurements and design

Status: the step 1 record: a prototype, its measurements and the design
proposed from them. The implementation differs in places;
[the decisions](2026-12-24-linked-shared-libraries-decisions.md) list where
and why. [The SDK guide](../sdk-guide.md#programs-that-share-libraries)
describes what is supported.

## Result

Two programs that link the same two libraries run on Node, Chromium, Firefox
and WebKit, and each library is compiled once per machine. At the size of a
static GTK program, loading a library costs each process 16-23 ms and four
different programs use 187-425 MiB less memory. At 1,000 functions sharing
only costs time.

Recommendation: continue to step 2, as an opt-in for large libraries that
several programs use.

## How it works

1. `cc -Wl,-Bdynamic ... -lfoo` links a non-PIC program against `libfoo.so`.
   wasm-ld gives each library symbol the program uses one 8-byte slot in
   guest memory. A call goes through a small stub that reads the slot; an
   address is read from a global loaded from the slot; a pointer in
   initialized data is copied from the slot at start.
2. The kernel worker reads the library names from the program at launch,
   compiles each library file once, and sends the module with the launch.
3. Before the program's constructors, libc finds, opens and binds the
   libraries with the loader `dlopen` already uses, then fills the slots.

The program imports nothing from its libraries, so it can start first and own
memory, the table and libc, as it does today. Slots live in process memory, so
threads and fork children see them without extra work.

A launch's modules are only a hint. libc names a library by the kernel's
content version of the file it opened. If the Worker has no module for that
version, it reads and compiles the file itself and reports it for later
launches.

## Measurements

MacBook, Apple M3 Max (14 cores), 36 GB, macOS 27.3.1. Node 24.22.1; Chromium,
Firefox and WebKit from Playwright 1.66, headless. 2026-12-24. Medians of three
rounds, each part in a new engine process. Other agents used one or two cores
during some rounds. The library is generated: about 300 bytes of code per
function, 20% of functions exported, one pointer to relocate per function.
`benchmarks/shared-libraries` holds the generator and runner.

### File size, bytes

| Functions | Shared library | Each shared program | Each static program |
|---|---:|---:|---:|
| 1,000 | 431,663 | 109,997 | 474,716 |
| 10,000 | 4,753,757 | 109,997 | 4,265,792 |
| 90,000 | 44,277,307 | 109,997 | 38,822,029 |

At 90,000 functions the library is 14% larger than the static program. The
fork instrumenter adds 6 MB of its code, because it cannot tell which of a
library's address-taken functions may reach a fork.

### Start, ms from the spawn request to the first output (static / shared)

"First" is the first program on a new machine. "Second" is the first run of
the other program. "Later" is the median of ten more runs.

| Engine | Functions | First | Second | Later |
|---|---|---|---|---|
| Node | 1,000 | 67 / 89 | 9 / 15 | 5 / 9 |
| Node | 10,000 | 85 / 106 | 23 / 18 | 10 / 12 |
| Node | 90,000 | 170 / 211 | 102 / 42 | 59 / 28 |
| Chromium | 1,000 | 39 / 50 | 12 / 20 | 8 / 15 |
| Chromium | 10,000 | 47 / 63 | 20 / 21 | 13 / 17 |
| Chromium | 90,000 | 114 / 147 | 79 / 30 | 48 / 26 |
| Firefox | 1,000 | 60 / 74 | 15 / 21 | 15 / 18 |
| Firefox | 10,000 | 86 / 106 | 32 / 20 | 18 / 18 |
| Firefox | 90,000 | 236 / 333 | 181 / 40 | 61 / 36 |
| WebKit | 1,000 | 57 / 76 | 27 / 39 | 20 / 36 |
| WebKit | 10,000 | 65 / 91 | 32 / 40 | 23 / 28 |
| WebKit | 90,000 | 148 / 178 | 96 / 41 | 68 / 41 |

Later static starts are slow at 90,000 functions partly because every launch
reads the whole program again. A library launch checks only the file version.
Doing the same for programs would narrow this gap without shared libraries.

### Loading libraries, ms per process, later starts

"Host work" is JavaScript that builds imports and records state.
"Data and table" and "relocations" run in the guest.

| Engine | Functions | Host work | Instantiate | Data and table | Relocations | Total |
|---|---|---:|---:|---:|---:|---:|
| Node | 1,000 | 2.4 | 0.2 | 0.2 | 0.0 | 2.8 |
| Node | 10,000 | 3.4 | 0.6 | 1.3 | 0.1 | 5.7 |
| Node | 90,000 | 6.8 | 3.3 | 11.0 | 0.7 | 21.9 |
| Chromium | 1,000 | 5.7 | 0.2 | 0.1 | 0.0 | 6.1 |
| Chromium | 10,000 | 6.5 | 0.4 | 0.3 | 0.1 | 7.5 |
| Chromium | 90,000 | 9.7 | 2.6 | 2.3 | 0.9 | 16.0 |
| Firefox | 1,000 | 4.6 | 0.4 | 0.1 | 0.0 | 5.2 |
| Firefox | 10,000 | 5.0 | 1.5 | 0.1 | 0.1 | 6.9 |
| Firefox | 90,000 | 9.2 | 12.2 | 0.6 | 0.7 | 23.0 |
| WebKit | 1,000 | 13.0 | 0.4 | 0.1 | 0.1 | 13.6 |
| WebKit | 10,000 | 10.4 | 0.5 | 0.3 | 0.2 | 11.8 |
| WebKit | 90,000 | 14.8 | 3.5 | 1.8 | 1.1 | 21.3 |

The first process also pays 13-17 ms for relocations in V8 at 90,000 functions,
which compiles that function then. The floor of 3-13 ms at 1,000 functions is
loader JavaScript that every new Worker compiles again.

### What changes the loading time, total ms at 90,000 functions

| Library | Node | Chromium | Firefox | WebKit |
|---|---:|---:|---:|---:|
| 1% exported | 16.3 | 14.5 | 17.0 | 20.1 |
| 20% exported (base) | 21.8 | 15.6 | 22.5 | 21.3 |
| 100% exported | 39.0 | 23.7 | 34.4 | 27.0 |
| 100% exported, also as Wasm exports | 176.7 | 144.3 | 84.1 | 129.5 |
| 9,000 pointers instead of 90,000 | 10.9 | 12.3 | 12.9 | 18.0 |

At 10,000 functions, letting others provide the functions whose address the
library takes (no `-Bsymbolic`) raises the total from 4.6 / 7.2 / 6.9 /
11.8 ms to 11.2 / 15.1 / 13.7 / 18.7 ms, because each such exported function
becomes an imported global.

180,000 pointers cannot be built: wasm-ld emits one function that performs
every relocation, and it exceeds the fork instrumenter's instruction budget.

### Memory over an idle machine, MiB (static / shared)

Four different programs:

| Engine | Functions | 1 program | 2 | 3 | 4 |
|---|---|---|---|---|---|
| Node | 10,000 | 77 / 81 | 119 / 113 | 150 / 137 | 178 / 155 |
| Node | 90,000 | 256 / 312 | 468 / 371 | 563 / 429 | 650 / 463 |
| Chromium | 10,000 | 55 / 58 | 90 / 86 | 115 / 109 | 140 / 126 |
| Chromium | 90,000 | 72 / 64 | 223 / 104 | 214 / 142 | 315 / 128 |
| Firefox | 90,000 | 292 / 355 | 467 / 365 | 660 / 402 | 847 / 422 |
| WebKit | 10,000 | 39 / 53 | 67 / 66 | 90 / 73 | 120 / 93 |
| WebKit | 90,000 | 317 / 348 | 420 / 280 | 595 / 297 | 711 / 316 |

Four copies of one program at 90,000 functions, which already share their code
today: Node 556 / 475, Chromium 119 / 123, Firefox 349 / 413, WebKit 361 / 305.

Values are process-tree footprints and move by tens of MiB with garbage
collection. Firefox at 10,000 functions is within that noise, so it is left
out. At 1,000 functions an earlier round showed no saving.

### Fork, ms until the child runs (static / shared)

| Functions | Node | Chromium | Firefox | WebKit |
|---|---|---|---|---|
| 1,000 | 7 / 14 | 13 / 22 | 17 / 21 | 29 / 44 |
| 10,000 | 8 / 20 | 13 / 25 | 17 / 24 | 28 / 42 |
| 90,000 | 17 / 32 | 17 / 32 | 24 / 42 | 34 / 54 |

A child instantiates each library again. `posix_spawn` does not pay this.

### Calls, ns (static / shared)

| Engine | Into the library | Library to a program callback | Within the library | Library variable from the program |
|---|---|---|---|---|
| Node | 2.4 / 4.5 | 1.5 / 2.1 | 0.3 / 0.3 | 1.5 / 1.7 |
| Chromium | 2.4 / 4.5 | 0.3 / 2.4 | 0.3 / 0.3 | 1.4 / 1.7 |
| Firefox | 3.5 / 4.5 | 1.4 / 2.4 | 0.3 / 0.3 | 1.5 / 1.7 |
| WebKit | 0.3 / 2.1 | 0.5 / 1.8 | 0.3 / 0.3 | 1.9 / 0.5 |

Engines cannot inline across the boundary. Tail-calling stubs were slower in
Firefox and WebKit.

### Compilations

Every shared run compiled the library once: 72 runs, 12 or 13 launches each.
The two-library fixture also compiled each library once on every engine across
nine launches: programs, fork children, a thread, an exec, and a third program
that uses `dlopen`. A library that no program links and that is first opened
with `dlopen` is compiled by that process, then shared with later launches;
two processes that open it at the same moment can each compile it.

### The implementation, measured again

Same machine and method, three rounds, 2026-12-24. Static / shared. Measured
before `develop` gained the checks that stop killed programs in WebKit (#2188).

| Engine | Functions | First, ms | Second, ms | Later, ms | Fork, ms |
|---|---|---|---|---|---|
| Node | 1,000 | 69 / 81 | 10 / 12 | 5 / 8 | 7 / 13 |
| Node | 10,000 | 78 / 101 | 19 / 15 | 9 / 10 | 8 / 14 |
| Node | 90,000 | 164 / 233 | 95 / 42 | 54 / 30 | 18 / 35 |
| Chromium | 1,000 | 40 / 54 | 13 / 20 | 8 / 15 | 13 / 22 |
| Chromium | 10,000 | 48 / 68 | 19 / 21 | 13 / 17 | 13 / 26 |
| Chromium | 90,000 | 121 / 184 | 81 / 30 | 46 / 26 | 18 / 34 |
| Firefox | 1,000 | 60 / 74 | 15 / 19 | 14 / 17 | 17 / 20 |
| Firefox | 10,000 | 83 / 106 | 30 / 19 | 17 / 17 | 16 / 23 |
| Firefox | 90,000 | 240 / 427 | 198 / 40 | 61 / 36 | 24 / 42 |
| WebKit | 1,000 | 58 / 80 | 27 / 34 | 20 / 34 | 29 / 45 |
| WebKit | 10,000 | 67 / 93 | 34 / 34 | 24 / 28 | 29 / 50 |
| WebKit | 90,000 | 143 / 210 | 96 / 40 | 66 / 45 | 36 / 56 |

Memory over an idle machine at 90,000 functions, MiB, different programs:

| Engine | 1 program | 2 | 3 | 4 |
|---|---|---|---|---|
| Node | 259 / 385 | 487 / 454 | 612 / 520 | 700 / 569 |
| Chromium | 61 / 158 | 211 / 197 | 203 / 229 | 303 / 148 |
| Firefox | 291 / 482 | 467 / 433 | 659 / 472 | 845 / 491 |
| WebKit | 317 / 294 | 419 / 306 | 593 / 324 | 784 / 346 |

The library is 57 MB instead of 44 MB, because it no longer goes through
`wasm-opt`, which makes its first compilation slower and its code larger. That
step had broken new threads. zlib grew by 5%, the generated library by 30%.

In a memory group on Node, sharing the translated library lowered later starts
of one program from 240 to 114 ms at 1,000 functions and from 1,102 to 127 ms
at 10,000 (one run each, 11 starts).

## Proposed design

**Names and lookup.** The program records its libraries in link order, for
libc in memory and for tools in the `kandelo.dynlink` section. The name is the
library's soname, or its file name when it has none. libc searches as `dlopen`
does: `LD_LIBRARY_PATH` unless the program is set-ID, then a run path if the
link gave one, then `/lib:/usr/local/lib:/usr/lib`. The SDK must stop dropping
`-soname` and `-rpath`.

**Library interface.** Default-visibility symbols only, listed in the dynamic
symbol index and not as Wasm exports. The SDK passes `--export-all` today.

**Symbol lookup.** The program first, then its libraries breadth first in link
order. A library uses its own ordinary functions and variables, so a program
cannot replace an ordinary function that a library calls internally, including
through preloading. It can replace a weak function, which wasm-ld imports. An
ordinary function has one address everywhere; a weak function that several
modules define has one in each
([D2](2026-12-24-linked-shared-libraries-decisions.md)).

**Position-independent code.** A program needs `-fPIC` only in files that read
library variables or take library function addresses. The linker names the
symbol otherwise. Packages that opt in should compile with it throughout.

**Start.** libc initializes, maps every library, binds them all, relocates,
runs library constructors with dependencies first, then the program's
constructors, then `main`. Exit runs the reverse. The prototype instead
finishes one library before mapping the next, so it rejects dependency cycles.

**Relocations.** Store them as a table that a loop applies, not as generated
code. This removes the limit above and V8's first-run compile.

**libc.** One copy, in the program. The link pulls in and lists every libc
function its libraries import, and fails if one does not exist. A library
updated later to need another libc function stops the program at start with a
message, so the package resolver must relink programs when a library's imports
change. A shared libc can come later without changing this format.

**Thread-local data.** Each library has its own block per thread, as today.
`errno` works because it is reached through a function. A program cannot name
a library's thread-local variable directly; the library must offer a function.

**C++.** One C++ runtime per process, in the program, with one exception tag
that the link exports to the libraries. Each C++ library links only the small
unwinder object that holds its thread-local landing-pad context. An experiment
outside the fixture threw and caught by type in both directions and used
`dynamic_cast`, `typeid` and virtual calls correctly. With a runtime copy per
library, the current arrangement for plugins, the program did not catch the
library's exceptions. A C program that uses a C++ library must link the C++
runtime. Templates and inline functions defined on both sides are untested.

**Fork, exec, threads.** Fork children and threads get the same modules in
their launch message and map them at the recorded addresses. The fork archive
names a shared module instead of copying its bytes into guest memory. Exec
starts over with the new program's libraries.

**Mismatches.** Checked before `main`, exit status 127:
`program-a: error while loading shared libraries: symbol not found: base_sum`.
Missing libraries, missing dependencies, files that are not libraries and wrong
pointer widths report the same way. A changed function type traps only when
called today, so index rows should carry a type hash the loader compares.
Changed structure layouts cannot be detected, as on other systems.

**ABI.** Existing programs and libraries are unaffected. New programs should
import `kandelo.loader.v3`, so an older host refuses them instead of failing
part way. That interface carries the by-version inspect and map requests. The
index gains a version with type hashes. Libraries gain the fork instrumenter's
table-baseline export. The kernel gains one export, which needs a
`HOST_ADAPTER_VERSION` bump. `ABI_VERSION` can stay unless review finds
otherwise.

## Prototype shortcuts to replace in step 2

- libc reads a file's version with a private `fcntl` command, and loader
  requests 7 and 8 are not in the generated contract. The ABI snapshot is not
  regenerated, so its check is expected to fail.
- `host/src/shared-libraries.ts` repeats libc's search directories in
  TypeScript to find what to compile early. The kernel should own that.
- Programs started from bytes instead of a path compile libraries in their own
  Worker the first time.
- A library read for `dlopen` is not checked again for a write during the read.
- Loading-time diagnostics are compiled in.

## Not covered

- wasm64 and memory groups.
- Thread start time and per-thread memory with large libraries. Each thread
  instantiates every library.
- Native Safari, Linux, and the conformance and benchmark suites.
- Any real library. The generated code has no large API surface, so call cost
  on a real workload is unknown.
