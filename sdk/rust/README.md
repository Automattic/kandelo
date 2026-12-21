# Rust target for Kandelo (`wasm32-unknown-kandelo`)

This directory holds the Rust cross-compilation target for Kandelo.

- `wasm32-unknown-kandelo.json` — `no_std`/`alloc` target spec
  (`target-family = ["wasm"]`).
- `wasm32-unknown-kandelo-std.json` — full-`std` target spec
  (`target-family = ["unix", "wasm"]`, so `std` selects its unix
  platform layer while `stdarch`'s wasm SIMD still compiles).

Both set `os = "kandelo"`, `env = "musl"`, and bake in
`+atomics,+bulk-memory,+mutable-globals` (required because the SDK link
contract uses `--shared-memory`).

## Building a guest today (spike-stage manual flow)

From the repo root, inside `scripts/dev-shell.sh`:

```
# no_std / alloc
cargo build --release -Z json-target-spec \
  -Z build-std=core,alloc,compiler_builtins \
  --target sdk/rust/wasm32-unknown-kandelo.json

# final link through the SDK (pulls crt1 + libc.a + channel glue)
wasm32posix-cc empty.c target/wasm32-unknown-kandelo/release/lib<name>.a \
  -o <name>.wasm

# run on the kernel
npx tsx examples/run-wasm.ts <name>.wasm
```

`std` builds use the private sysroot with a prebuilt `std` (from
`scripts/build-rust-sysroot.sh`, which runs the Rust SDK program's
`src/sysroot.rs`); see below.

## Quick start: `wasm32posix-cargo`

From a Rust package directory, inside `scripts/dev-shell.sh`:

```
wasm32posix-cargo run --release -- [prog args]   # build + run
wasm32posix-cargo build --release                # just build
```

`wasm32posix-cargo` is the Rust SDK's Cargo entry point
(`crates/kandelo-rustc`), the same program Kandelo runs as `cargo`. It
assembles the private sysroot (including the prebuilt `std`) on first
use, builds for `wasm32-unknown-kandelo-std` unless told otherwise, makes
the SDK's rustc Cargo's compiler, sets the musl-time64 env var, and runs
programs with `examples/run-wasm.ts` (Cargo's runner setting). The SDK's
rustc prepares each linked program when it links: it keeps names and
debug source lines, and fork-instruments programs that use fork (e.g. a
`std::process` command that needs `pre_exec`). The manual flow below is
what it automates.

The wrapper also builds a project's registry `libc` and `psm` as the SDK's
Kandelo ports, without changing its `Cargo.toml` or `Cargo.lock` (see
[SDK-owned crate ports](#sdk-owned-crate-ports)). It points the `cc`
crate's C, C++ and archiver tools for the Kandelo target at the SDK's
drivers (`CC_`, `CXX_`, `AR_` and `CXXSTDLIB_wasm32_unknown_kandelo_std`)
unless the caller sets one for that target.

## Building a full-`std` program (bin crate)

`std` programs use a normal `fn main` and are linked directly by the SDK
(the target spec sets `linker = wasm32posix-cc`,
`linker-flavor = wasm-lld-cc`, and `entry-name = __main_argc_argv`, so
rustc drives the SDK driver and its `lang_start` entry connects to
Kandelo's crt1). `cargo build` produces a runnable `.wasm` directly — no
staticlib or separate link step. `scripts/build-rust-sysroot.sh`
installs the target spec into the private sysroot and compiles `std` and `libtest` for
it once, so the target is selected by name with no `-Z build-std`. It
installs the SDK's rustc there as `rustc-kandelo`; output it links is
prepared like `wasm32posix-cargo`'s. Package recipes set
`KANDELO_RUSTC_PREPARE=0`, because their install step prepares programs
under the package's fork policy.

The SDK supplies the linker and CRT objects; the target disables Rust's
self-contained linker fallback. It does not require a separate Rust-bundled
`gcc-ld` directory in the sysroot.

For example:

```
RUSTC=$HOME/.kandelo/rust/rustc-kandelo \
RUST_LIBC_UNSTABLE_MUSL_V1_2_3=1 \
cargo build --release --target wasm32-unknown-kandelo-std

npx tsx examples/run-wasm.ts \
  target/wasm32-unknown-kandelo-std/release/<name>.wasm [args...]
```

The installed standard-library rlibs retain LLVM bitcode, so consumers can
use their upstream thin or fat LTO release profiles. The sysroot builder
sets `embed-bitcode=yes` during its bootstrap build; consumers do not need
to disable LTO or rebuild `std` themselves.

`std::env::args`, `std::env::var`, `std::fs`, `std::time`, and `HashMap`
all work. See `programs/rust/std-hello/`.

## Porting Rust dependencies

### Optional unwinding profile for native guest libraries

The default target remains `panic = "abort"`. A private sysroot build may set
`CARGO_PROFILE_RELEASE_PANIC=unwind`; the sysroot builder fingerprints that choice,
selects the matching original Rust panic runtime, and records the strategy in its
private target specification. Use a separate `KANDELO_RUST_DIR` for that profile.
The abort test harness keeps its existing subprocess isolation; the unwinding
profile uses the normal Rust test harness.

Kandelo selects Rust's original Wasm unwinder instead of an external Unix
`libunwind`. The unwinding profile also needs the explicit exception-handling
target feature and modern Wasm EH lowering. PIC flags must apply to std and its
consumer alike and remain part of their build identity. A linked library must
expose its intended C ABI and retain its real C-runtime imports in the executable;
the SDK honors `--no-export-dynamic` and keeps the real `fork` service for `-ldl`
programs so normal instrumentation can provide the loader's activation owner.
This does not relax side-module admission or select a broader fork profile.

A standalone shared-library diagnostic has caught an intentional Rust panic,
run its stack destructor, unloaded and exited on Node, Chromium, Firefox and
WebKit separately. The ordinary Rust std suite also passes with abort-on-panic.
These checks do not qualify arbitrary Rust libraries, worker TLS retirement,
fork replicas, allocation failures or a JavaScript consumer's error mapping.

Compiling `std` does not make every crate recognize a new operating system.
Separate target-selection failures from missing runtime behavior before
changing a dependency. The full target reports `target_os = "kandelo"`,
`target_env = "musl"`, and both `unix` and `wasm` target families. Keep those
facts true: neither an application nor a build wrapper should pretend the
target is Linux, WASI, or a browser.

The sysroot applies `std-kandelo.patch` in addition to the overlaid files.
Kandelo selects the ordinary POSIX `F_DUPFD_CLOEXEC` implementation for
`BorrowedFd::try_clone_to_owned`, `OwnedFd::try_clone` and `File::try_clone`.
The upstream architecture-only wasm32 fallback otherwise returns Unsupported
even though Kandelo implements descriptor duplication. Non-Kandelo wasm32
targets retain that fallback. `StdioExt::set_fd`, `take_fd` and `replace_fd`
use `dup2` the same way. The patch participates in the sysroot input
digest and package cache identity. `std-boundaries` exercises descriptor
lifetimes, shared offsets, positioned I/O and stdout redirection through
the ordinary SDK.

`std::process::Command` starts children with Kandelo's `posix_spawn`, which
creates them without fork. Upstream std only does that on a fixed list of
targets; the patch adds Kandelo. A command that sets `PATH` for a bare program
name is resolved against the child's `PATH`, as `execvp` would after fork.
Commands that `posix_spawn` cannot express (`pre_exec`, `uid`, `gid`, `groups`,
`chroot`) still fork, so a program that uses `std::process` still imports
`kernel_fork` and is fork-instrumented. Building std and the program with
`--cfg kandelo_spawn_only` removes that fallback: those commands then fail
with `ErrorKind::Unsupported`, and the program needs no fork instrumentation.
The `rustc` package builds the compilers that way. `programs/rust/spawn-demo`
checks both builds on Node (`host/test/rust-std-spawn.test.ts`) and in
browsers (`apps/browser-demos/test/rust-std-spawn.spec.ts`).

### Diagnose the first failing crate

- Inspect the pinned `Cargo.lock`, enabled features, and the failing crate's
  `cfg` branches. A crate that treats all `wasm32` targets as browser-only can
  select both its Wasm stub and its Unix implementation. Prefer its real Unix
  implementation where Kandelo supplies the required APIs.
- Explicit OS lists may omit Kandelo even when a suitable implementation
  exists. For example, mio 0.7.6 needs Kandelo added to its epoll, eventfd,
  pipe2, atomic socket, and accept4 selections. Check associated public types
  as well as private functions; their conditional fields must agree.
- A function that compiles or links may still lack correct runtime semantics.
  Check `docs/posix-status.md` and relevant platform contracts, then run a
  guest probe. Missing readiness, signal, socket, or thread behavior belongs
  in the platform, not in a dependency workaround. A successful C epoll probe
  alone does not establish that mio's event loop works.
- On wasm32 musl with time64, `libc::timespec` has private padding. Initialize
  the complete value (for example with `unsafe { std::mem::zeroed() }`, which
  is valid for this integer-only C struct), then assign `tv_sec` and
  `tv_nsec`. Do not remove padding, change the SDK layout, or substitute a
  hand-written FFI declaration to make a struct literal compile.
- Check other FFI layouts against the SDK headers too. Upstream's wasm32
  musl definitions can describe WALI rather than Kandelo. A short
  `sigset_t`, for example, shifts `sigaction.sa_flags` and can make a real
  signal callback trap even though registration succeeded. Check sizes,
  alignment, and field offsets, then exercise the callback at runtime.
- Keep optional hardware features separate from ordinary functionality. A
  Linux V4L webcam feature does not need to be enabled for text/file chat.
  State the shipped feature set rather than silently claiming the omitted
  functionality works.

### Build reproducibly through the registry

Use `packages/registry/termchat/` for a standalone Rust executable example,
and librsvg/rsvg-convert for Rust plus native library dependencies. Recipes
must use a private source tree, Cargo home, target directory, patched-crate
directories, and Rust sysroot below the resolver work root. Do not patch the
user's Cargo registry or write build products into the reviewed recipe.

`scripts/package-rust-build-env.sh` supplies a reusable crate or workspace
environment. Source it **inside a subshell** and call:

```bash
kandelo_package_rust_build_env "$REPO_ROOT" "$SRC" "$WORK" "$PATCHES"
cargo build --locked --release --target wasm32-unknown-kandelo-std \
  --target-dir "$WORK/target"
```

The helper assembles Kandelo's private Rust sysroot, pins the dependency graph
to its libc fork, vendors registry crates against lockfile checksums, and
applies reviewed patches named `<crate>-<exact-version>.patch` to private
copies. It then builds offline. These are build-local `[patch.crates-io]`
overrides, not unverified replacement dependencies. Patches should explain
the upstream portability issue and retain the crate's runtime contract.
Carry narrow changes suitable for upstream review; do not replace an event
backend merely to avoid implementing an API Kandelo already exposes.

#### SDK-owned crate ports

Some crates need the same Kandelo port in every package that locks them.
Those patches live in `sdk/rust/crate-patches/<crate>-<exact-version>.patch`,
with the same headers as package patches. The helper applies each one
whose version the package's `Cargo.lock` selects, together with the
package's own patches. Once the SDK ports a crate at one version, a lockfile
that selects another version of it fails the build until that version is
ported too. A package must not carry its own copy of an SDK-owned patch.

`psm` is ported this way. It switches `stacker`'s stack segments, and on
Kandelo a stack switch must move the thread's shadow-stack window with
`__stack_pointer` (see the
[SDK guide](../../docs/sdk-guide.md#why-an-8-mib-main-thread-stack)).
Upstream `psm` moves only the pointer, so the first switch raises `SIGSEGV`.
`stacker` cannot read the stack limit on Kandelo, so every `maybe_grow`
switches on its outermost call. Every Rust package recipe gets the port
through this helper.

`libc` is ported the same way, from `sdk/rust/libc-upstream` and
`sdk/rust/libc-kandelo.patch`: upstream `libc` has no Kandelo module, so a
registry `libc` fails to build. The patch header explains the port and its
exit condition, upstream recognition of a Kandelo tier-3 target.

User projects get both ports from `wasm32posix-cargo` and the in-guest
`cargo` (`crates/kandelo-rustc/src/sdk_crates.rs`). For `build`, `run`, `check`,
`test`, `bench`, `doc`, `rustc`, `rustdoc`, `clippy`, `tree` and
`metadata`, they:

1. resolve the project with `cargo metadata`, which updates or checks its
   `Cargo.lock` as the build would, honoring `--locked`, `--frozen` and
   `--offline`;
2. for each crates.io `libc` 0.2 or `psm` in the graph for the build
   target, select the port: the SDK's `libc`, or a copy of the locked
   `psm` source with its port applied, under
   `<target-dir>/kandelo-sdk-crates/`;
3. copy `Cargo.lock` there, move its `libc` to the port's version and its
   `psm` to the patched copy, and build with `resolver.lockfile-path`
   pointing at that copy.

Each of these commands that uses a port says so on stderr, unless given
`-q` or `CARGO_TERM_QUIET=true`. It prints one line per port: the
version that builds, the version `Cargo.lock` selects when the two
differ, and the port's path. A final line names the opt-out:

```
Kandelo: using the SDK's port of libc 0.2.185 for Cargo.lock's 0.2.191 (/usr/share/kandelo/rust-sdk/crates/libc)
Kandelo: using the SDK's port of psm 0.1.21 (crates.io source patched by /usr/share/kandelo/rust-sdk/crates/patches/psm-0.1.21.patch)
Kandelo: ports listed in /home/maker/project/target/kandelo-sdk-crates/ports.txt
Kandelo: KANDELO_RUST_SDK_CRATES=0 uses the crates.io copies instead
```

`cargo tree` and `cargo metadata` show the ports, so they describe the graph
that builds. Each build also writes
`<target-dir>/kandelo-sdk-crates/ports.txt`, with one tab-separated row per
port: the crate, the version `Cargo.lock` selects, the version that builds,
the port, and the patch's SHA-256 (`-` for `libc`, whose port is a whole
crate). A build that uses no port removes the file. A build with
`KANDELO_RUST_SDK_CRATES=0` leaves the file as it was.

The project's `Cargo.toml` and `Cargo.lock` never change, and plain
`cargo` outside the SDK builds the upstream crates. A project that patches
`libc` or `psm` itself, or takes them from Git or a path, keeps its own.
Two cases fail with an explanation: a locked `psm` version without a port
here, and dependencies that require a newer `libc` than the port. Set
`KANDELO_RUST_SDK_CRATES=0` to build with the registry crates instead;
registry `libc` then fails to build. The guest has no `patch` program, so
its `cargo` applies the ports with a strict built-in applier. The SDK
installs the guest's ports under `/usr/share/kandelo/rust-sdk/crates/`.

The helper keeps patched path dependencies below the staged application's
workspace root and the libc fork inside the private Rust sysroot. It excludes
the `.kandelo-rust`, `.kandelo-patched-crates`, and `.kandelo-vendor` directory
roots from workspace membership while preserving upstream members, exclusions,
and other settings. These crates remain dependencies; Cargo must not treat
them as application workspace members. Excluding only their `/**` contents
does not reliably exclude nested path dependencies. Cargo otherwise
hashes absolute paths into crate identities even when compiler source paths
are remapped. It also remaps emitted paths for both `std` and the application,
and the sysroot builder includes compiler flags in its freshness stamp.
Verify a new recipe with independent builds in two cache directories and
compare executable bytes. A same-key cache-winner mismatch is a reproducibility
failure to investigate, not permission to overwrite the existing generation.

List the helper, patches, Rust target JSON, libc submodule and patch, std
overlay, and sysroot builder in `build.toml.inputs`. Cargo's lockfile owns
Rust crate dependencies; `package.toml.depends_on` owns native registry
dependencies. Auxiliary non-Cargo downloads still need declared inputs.
Do not describe Cargo vendoring as proof that the entire build is hermetic.

Keep guest Cargo configuration in its subshell: the install helper invokes
the repository's host Cargo and must not inherit a guest vendor tree or
`RUSTC` wrapper. A `[patch]` path dependency loses Cargo's registry lint cap;
the helper caps guest lint severity at warnings so newer compiler lints do
not turn an old dependency's `deny(dead_code)` into a consumer build error.
Type, link, and runtime errors remain errors.

### Validate the consumer

After building, inspect imports and run the real application through ordinary
guest sockets, PTYs, files, and process lifecycle on Node and browser hosts.
For a TUI, verify keyboard input, resizing, and terminal restoration; for
networking, verify peer discovery, actual payload delivery, and disconnects.
Treat a `--help` run as startup evidence, not application validation. Build
and test against current ABI artifacts; do not reuse stale kernel or sysroot
outputs after changing the platform.

Exercise delayed work too. Rust's timed parking uses absolute
`FUTEX_WAIT_BITSET` deadlines, while musl commonly uses relative `FUTEX_WAIT`
timeouts. A working mutex or first message does not prove either timed
parking or subsequent timer-driven file chunks work.

### Linking Rust static libraries with an embedded Rust runtime

The Kandelo std port marks Rust's existing Wasm `rust_eh_personality` abort
helper as a weak fallback. This permits a guest executable to link a Kandelo
Rust static library alongside an embedded engine built with Rust's standard
Wasm target, without two strong definitions of that same compiler helper.
The original helper body remains unchanged. Rust's actual Wasm exception
handling uses `__gxx_wasm_personality_v0`, which this change does not alter.
Panic strategy, allocation, syscall and exception behavior remain governed by
the selected original runtimes; this is not a general license to combine
incompatible Rust ABIs.

The Node-port cleanup keeps that annotation provisionally. A single shared
Rust standard-library/panic owner has not been established for the engine's
standard Wasm target and the Kandelo adapter target. Link success does not
qualify that combination. Retiring the annotation requires a concrete shared
SDK runtime design, exact panic/exception/allocator ownership and qualification;
changing the target/sysroot or panic ABI requires separate review.
