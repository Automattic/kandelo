# Host TypeScript to Rust: The Whole Plan

Status: **approved by the maintainer on 2026-12-25, with the
[decisions](#decisions) below.**

This extends [Program Control in Rust](2026-12-24-rust-program-control-design.md),
which covers how programs start, fork and end, to everything else in `host/src`.
It also takes in the unfinished steps of
[Guest waits into Rust](2026-09-27-guest-waits-into-rust.md).

## The rule

Code moves to Rust, or goes away, unless there is a solid reason to keep it in
JavaScript. The one solid reason so far is that it needs an object only the
engine or platform has: a Worker, a memory, a module, a message port, the page,
WebGL, an audio worklet, browser storage, `fetch`, Node's files and sockets.
Then only the lines that touch the object stay. "It works", "it is easier in
JavaScript" and "each host does it differently" are not reasons.

Each change is judged by the TypeScript it deletes.

## Where we are

`host/src` has about 174,000 hand-written lines of TypeScript. The kernel
Worker, `kernel-worker.ts`, is 35,000 of them. Every file was sorted by reading
it or its outline and searching for its callers, at the commit that adds host
adapter 85. The numbers are estimates.

| What should happen to it | Lines |
|---|--:|
| Moves into the kernel: rules and state, much of it a copy of what the kernel has | 62,000 |
| Moves into a Rust module that runs beside each program | 30,000 |
| Moves into Rust libraries: parsers, codecs, TLS, HTTP, build tools | 26,000 |
| Is deleted: unused, outdated, or test code inside production classes | 21,000 |
| Stays, because of an engine or platform object | 35,000 |

| Area | Now | Left at the end |
|---|--:|--:|
| `kernel-worker.ts` | 35,400 | 4,000 |
| The two entries and the other top-level files | 53,000 | 15,000 |
| Beside the program: Worker body, fork, library loading | 47,700 | 6,500 |
| Files, network and devices | 38,200 | 9,000 |
| **All** | **174,000** | **about 35,000** |

This does not mean writing 118,000 lines of Rust. Often the Rust exists, and the
TypeScript only keeps a copy of its state.

## Progress

On 2026-12-26 `host/src` has about 137,000 hand-written lines on `develop`, and
about 128,500 with the open pull requests of track 1.

| Track | State |
|---|---|
| 0. Unused code | Done: #2292, #2315, and the open pull requests |
| 1. Program control | Steps 1 to 6 are merged. Step 7, memory groups, is open: #2411 and those on top of it |
| 2. System calls | Started: blocked calls first. Shared mappings of host files have no owner yet |
| 3. Beside the program | Started: the fork core first. JavaScript errors across a fork are gone in an open pull request |
| 4. Files and saved computers | Merged. Compaction still waits in TypeScript (#2409) |
| 5. Network | Started |
| 6. Devices | Merged |
| 7. The page and the kernel | Not started. It waits for track 1 to merge, because both change the two entries |
| 8. Build tools | Merged, except `linux-run`, which has started |
| 9. Final sweep | Last |

## What is kept twice today

These copies are the best reason to do this. Each one can disagree with the
kernel.

| In TypeScript | In the kernel |
|---|---|
| Waiting `poll`, `select`, reads, writes, `accept`, and their timers | Wait queues, already used by calls made in a program's own Worker |
| How each system call's pointers are read and written back | The same tables in `crates/shared`, and a second reader for in-thread calls |
| `alarm` and POSIX timers, and 190 lines that compare the two | The process's own timers |
| Shared mappings of files in host directories | `SharedMappingTable` |
| A TCP and UDP layer: one listening socket is in up to six tables | Sockets and listeners |
| Which processes are stopped, replaced, reaped or starting | Process state |
| Which libraries are loaded (also a third time, in libc) | Library versions |
| A Wasm parser and the rules for what a program may import | `crates/wasm-artifact` |

## The work

Tracks can overlap, but within a track the order matters. Line counts are the
TypeScript each removes. The last column is what the Wasmtime host gains, which
is also what each step has to show there.

### 0. Remove what nothing uses (about 8,000 lines)

Several small PRs, no Rust: unused system call wrappers, the old polling mode,
the browser storage file system that no computer can mount, unused tar and zip
readers, a second Node file backend, counters that are written and never read.
This comes first because it makes every later change smaller.

### 1. Program control (the approved design, about 17,000 lines)

Steps 2, 5, 6 and 7. Added to them by this plan:

- Step 2 also lets the kernel grow and clear a program's memory. Then `mmap`,
  `mremap` and `shmat` finish in one kernel call.
- Step 5 also finishes step 1: about 1,000 lines still decide the order of
  teardown in TypeScript.
- Step 6 needs track 3's fork core before Wasmtime can fork.

### 2. System calls (about 14,000 lines)

| Step | Lines | Wasmtime gains |
|---|--:|---|
| a. Every blocked call waits in the kernel | 4,200 | Blocking pipes, sockets and `poll` |
| b. The kernel reads a call's arguments from the program itself | 2,000 | Every call that takes a pointer |
| c. Timers | 350 | `alarm` and POSIX timers |
| d. Shared mappings of host files | 3,200 | File mappings |
| e. Outside connections | 1,900 | Servers that can be reached |
| f. One kernel call serves one request, from start to finish | 2,500 | No argument code of its own |

### 3. Beside the program (about 41,000 lines)

A Rust module in each program's Worker, with a small memory of its own.

| Step | Lines | Wasmtime gains |
|---|--:|---|
| a. Requests to the kernel (exit, clone, fork, `mmap`) without JavaScript | 900 | The same imports |
| b. One Wasm parser and one set of import rules | 5,800 | Its own readers go |
| c. Fork core: saved frames, their order, the fork sequence | 6,700 | **Its first `fork`**, for C programs without libraries |
| d. Values that refer to functions and exceptions, across a fork | 8,900 | C++ exceptions across a fork |
| e. Library loading | 7,300 | `dlopen` |
| f. One body for programs and threads; WASI | 6,500 | The same body |

Creating instances, telling two function references apart, and catching crashes
stay with the engine.

### 4. Files and saved computers (about 6,000 lines)

Host directories get one name at a time, since the kernel has already walked the
path. The kernel reads the image. Opening, upgrading and compacting a saved
computer becomes one machine in Rust. That last part protects users' disks, so
it moves whole, with its tests, and with no change of format.

### 5. Network (about 8,000 lines)

The machine's network link moves into the kernel, and the host only carries
frames. HTTP and TLS become a Rust library outside the kernel, because only
browsers need them.

### 6. Devices (about 6,500 lines)

Keyboard and mouse rules, audio timing, GPU state and records. Drawing calls,
audio worklets and canvases stay.

### 7. The page and the kernel (about 13,000 lines)

The page sends requests as records that Rust reads, instead of about 100
separate kernel calls with pointers. Starting a machine and opening a saved one
become one request each. `NodeKernelHost` and `BrowserKernel` share one class.

### 8. Build tools (about 7,000 lines)

`binary-resolver.ts`, the image builder's helpers and `linux-run`. Nothing else
waits for these.

### 9. Final sweep

The tracks name about 120,000 of the 139,000 lines that should go. The rest is
types, imports, checks and comments around them, and small files that go with a
neighbour. So that nothing is missed, the last step takes every file still in
`host/src` and either names the engine or platform object it needs or moves it.
It includes [garbage-collected objects across a fork](#decided).

## Order

1. Program control step 2a (host adapter 85), then track 0.
2. The rest of step 2, with growth.
3. 2a, blocked calls. It needs nothing else, and 2e and 2f need it.
4. Program control step 5, with 3a.
5. 2b, 2c, 2d, then 2f.
6. 3b and 3c, then step 6 with `fork` on Wasmtime.
7. The rest of tracks 3 to 7, and program control step 7. Track 8 at any time.
8. The final sweep.

## Rules for every change

- It deletes what it replaces. Rust and TypeScript never decide the same thing.
- It works on Node and in Chromium, Firefox and WebKit, and its Wasmtime part
  is tested as it is made.
- Its description gives the change in lines under `host/src`.
- Launches and system calls are timed when they are touched. More than 3% slower
  is not finished, unless the cause is shown to lie outside the change.
- The tests move with the decision. About 1,800 lines of `kernel-worker.ts` exist
  only for tests, and they go as their subject moves.

A CI check should stop `host/src` from growing without a stated reason, once
track 0 has landed.

## Risks

- **A lost wake is a silent hang.** Today 10 and 50 ms timers may hide some. Each
  kind of blocked call needs a test that hangs without its wake.
- **Small calls across the boundary cost more than they save.** Rust gets lists
  and whole requests, not one call per item.
- **Speed.** Wasm has no AES instructions, and drawing calls would cross once
  more. Both are measured before they move.
- **WebKit counts every memory's limit.** The module beside each program needs a
  small, fixed one.
- **Opening browser storage is asynchronous.** The kernel has to ask for a file
  and carry on when it is told the file is open.

## Decisions

Made by the maintainer on 2026-12-25:

- **The protection against replaced JavaScript functions goes** (about 2,150
  lines and more in tests). The kernel Worker keeps its own copies of functions
  such as `Reflect.apply`, in case other code in that Worker replaces them. Only
  our own bundle runs there. The bounds checks stay.
- **JavaScript errors held across a fork: test, then remove** (about 4,300
  lines). A forked child could receive a JavaScript error that its parent had
  caught. The test: in Chromium 160, Firefox 162, WebKit 27.2 and Node 24, no
  program can catch a stack overflow, also not one inside a host function. So
  the code goes, and such a fork ends the program with a clear message.
- **Public names that nothing in this repository uses are removed**, such as
  `OpfsFileSystem`. A changelog entry names each one.
- **The program ABI rises before tracks 3d and 3e.** Four older formats, about
  1,900 lines, must stay until it does, and those tracks would otherwise carry
  them. Every program is then rebuilt once.
- **Garbage-collected objects across a fork wait until the end.** Their code,
  about 2,000 lines, stays in JavaScript until the final sweep, which has to
  move it to Rust or remove it. It is not one of the reasons to keep TypeScript.
  Nothing uses it today: of 9,281 Wasm files in the local build cache, only two
  define such objects, and both are Binaryen's own test data. Until then
  Wasmtime refuses such a fork with a clear message.
