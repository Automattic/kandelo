# Porting Guide

This guide covers how to port C, C++, and Zig software to Kandelo, create Node.js runners, and prepare browser-facing package images.

## Overview

The general workflow is:

1. Cross-compile the software using the SDK (see [SDK Guide](sdk-guide.md))
2. Create a runner script or package image that loads the kernel and program
3. Handle any platform-specific needs (filesystem setup, fork/exec support, networking)

## Porting C Software

### Step 1: Cross-compile

Most C projects use autoconf, CMake, or plain Makefiles. The SDK handles all three.

**Autoconf projects** (dash, grep, sed, coreutils):
```bash
wasm32-kandelo-configure [--enable-static] [other flags]
make
```

The SDK permits unresolved executable symbols only from its generated list
of base host imports and versioned extensions. Ordinary Autoconf link probes
reject missing functions. Shared-library side modules still allow unresolved symbols
because the dynamic loader resolves them against the main program.
See [SDK Guide](sdk-guide.md) for the linking contract.

The configure wrappers load `sdk/config.site` for target cache answers.
If a cached result disagrees with the target, inspect the actual sysroot:

```bash
wasm32-kandelo-nm "$KANDELO_SYSROOT/lib/libc.a" | grep -E ' [TW] function_name$'
```

`T` and `W` identify defined functions, including weak definitions; `U`
is an unresolved reference. A function that links may still report
`ENOSYS` at runtime, so symbol presence is not proof of syscall support.
For a function supplied by a dependency, inspect that dependency's target
archive and include its required libraries in `LIBS`.

Inspect upstream's `configure.ac`, macros, or generated `configure` before
seeding cache answers. Custom probes may use different keys or meanings
from `ac_cv_func_<name>`. For example, jq's `AC_FIND_FUNC` macros also read
`ac_cv_funclib_<name>`; a cached `ac_cv_func_<name>=yes` can skip populating
that key and leave the custom result empty. Its math probes use
`ac_cv_lib_m_<name>`. Seed the keys the macro actually consumes from target
evidence, preserving each macro's expected answer format, rather than
forcing features off to make the build pass.

Cross-compilation still prevents configure from running target programs.
Use verified target answers, and investigate a failed probe's actual
compile/link diagnostic before adding a cache override. Check
[POSIX status](posix-status.md) for runtime semantics, and declare required
libraries explicitly in `LIBS` rather than forcing library searches to
report success.

**CMake projects** (MariaDB and its PCRE2 build):

Source `sdk/activate.sh` and use `sdk/cmake/kandelo-toolchain.cmake` for wasm32
or `sdk/cmake/kandelo-wasm64-toolchain.cmake` for wasm64. Both set the system
name to `Kandelo`, select Unix behavior, link executable probes through the
SDK, and produce executables with the `.wasm` suffix. The SDK is the sole owner of the
executable link contract used by recipes.

```bash
KANDELO_REPO=/path/to/kandelo
source "$KANDELO_REPO/sdk/activate.sh"
export KANDELO_SYSROOT="$KANDELO_REPO/sysroot"
cmake -S . -B build -DCMAKE_TOOLCHAIN_FILE="$KANDELO_REPO/sdk/cmake/kandelo-toolchain.cmake"
cmake --build build
```

**Makefile projects** (Redis, SQLite):
```bash
make CC=wasm32-kandelo-cc AR=wasm32-kandelo-ar RANLIB=wasm32-kandelo-ranlib [flags]
```

### Step 2: Handle common issues

**Missing features**: Check [wasm-limitations.md](wasm-limitations.md) for what cannot be implemented (mprotect, raw server sockets in browser, `PTHREAD_CANCEL_ASYNCHRONOUS`). Most software has graceful fallbacks for these.

**fork() support**: If the program uses `fork()` or fork-like behavior, pass
the link to `install_local_binary`, which runs `wasm-fork-instrument`, or run
it yourself after linking. Run no `wasm-opt` on its output: the output
records exact code offsets for resuming a fork. Fork-like behavior includes
`vfork()`, `_Fork()`, shell pipelines, command substitution, `system()`,
`popen()`, and helper processes implemented through fork.
```bash
"$REPO_ROOT/scripts/run-wasm-fork-instrument.sh" program.wasm -o program.wasm
```

The tool auto-discovers the fork-call closure via call-graph analysis (direct + indirect calls). No onlylist file is needed, and no manual tracing of fork paths. The SDK does not run `wasm-opt` on a link that can fork, and a recipe should not either: it discards the compiler facts the tool plans from and made most measured programs slower. If a measurement favors it for your program, set `pre` in its [fork optimization profile](package-management.md#fork-optimization-profiles). See "Optimization around instrumentation" in [fork-instrumentation.md](fork-instrumentation.md).

A project's own link-time optimization option (`-flto`, CMake's
`INTERPROCEDURAL_OPTIMIZATION`, Meson's `b_lto`) works, for programs that fork
too. It is the way to optimize a forking program across its files, since
`wasm-opt` isn't run on one. Measure before turning it on where the project
doesn't: it can make a program larger. See
[Link-time optimization](sdk-guide.md#link-time-optimization).

Instrumentation is mandatory for fork-using programs. Do not treat it as an
optional optimization, and do not use Binaryen Asyncify as a fallback. The host
requires complete `kandelo_fork_*` exports for fork continuation and rejects legacy
`asyncify_*` artifacts. See [fork-instrumentation.md](fork-instrumentation.md)
for the full transform and ABI.

**Thread support**: Programs that create threads (MariaDB, Redis) work via the kernel's `clone()` syscall. No special compilation flags needed, but the host runner must implement the `onClone` callback.

**C++ and libc++**: For C++ programs, depend on the `libcxx` package and
compile against its resolved headers and libraries. Package builds overlay
them onto a private copy of the SDK sysroot with
`kandelo_package_prepare_private_sysroot` (`scripts/package-build-roots.sh`);
never copy them into the shared worktree sysroot, whose contents would then
depend on build order. Do not copy libc++
headers from an arbitrary host LLVM install; the libcxx package generates and
ships a version-matched header tree with its `libc++.a` and `libc++abi.a`.
See `packages/registry/mariadb/build-mariadb.sh` for a complete example.

**Host code generators**: Some build systems run their own generators on the
build machine and compile the output for the target — `moc`/`rcc`/`uic` for Qt,
the same role `wayland-scanner` fills for Wayland. Declare the generator as a
`[[host_tools]]` entry and take it from `flake.nix`, not from an ambient host
install. When the generator ships as part of the same project being
cross-compiled, its version is usually locked to the target version: Qt's CMake
reads the host tools through `QT_HOST_PATH` and refuses a host/target mismatch,
so `flake.nix`'s pinned Qt fixes the version the recipe may declare. The
resolver understands only `>=` constraints, so a recipe needing an exact match
must check it itself and fail loudly. See
`packages/registry/qtbase/build-qtbase.sh`.

Perl's bundled host `miniperl` is configured separately from the Wasm target.
The pinned perl-cross defaults assume glibc's named `LC_ALL` components;
Darwin returns slash-separated components in category order. The Perl recipe
supplies the native format through `--host-set-*` options on Darwin only.
These options must not change the target interpreter's locale configuration
or disable its locale support. Set `KANDELO_BUILD_JOBS` to bound the recipe's
make parallelism independently of the outer package scheduler.

**Generators whose output must describe the target**: Some projects build a
helper from their own sources and run it to write headers or data files the
program reads, so the helper's answers have to be the target's: type sizes,
struct layouts, the OS name. Built for the build machine, it answers for the
build machine instead. Do not patch the layouts to agree; build the whole
project inside a Kandelo computer, where the helper is a wasm32 program like the
one it serves (see [Building inside Kandelo](package-management.md#building-inside-kandelo)).
NetHack's `makedefs`, `dgn_comp`, `lev_comp` and `dlb` run this way: see
`packages/registry/nethack/`, whose build machine script only prepares the
source and whose guest script runs `make`.

**A generator the pinned host package does not ship**: A host package built for
the build machine carries only the generators that machine's platform enables,
which is not always the set a cross-build needs. nixpkgs' darwin `qtbase` has no
`qtwaylandscanner`, because qtbase looks for the `Wayland::Scanner` it depends
on only `if(LINUX)`; a Qt Wayland cross-build on a Mac therefore stops at
`Failed to find the host tool "Qt6::qtwaylandscanner"`. Build the missing
generator in `flake.nix` from the same source and version the host package
pins, and publish the CMake package the cross-build looks for. Gate it on the
same condition the host package uses, so the platform that already ships the
generator does not receive a second copy. Keep it out of the recipe's own
output: a package archive is content-hashed and published, so a host binary
inside one makes an arm64 Mac and an x86\_64 runner produce different archives
for the same source. See `nix/qtwaylandscanner/` and
`host/test/qtwaylandscanner-host-tool.test.ts`.

Write that package's version file by hand, or clear `CMAKE_SIZEOF_VOID_P`
before `write_basic_package_version_file`. CMake's helper bakes the pointer
width of the machine that built the tool into a bitness check, and a wasm32
consumer then rejects the package it just found — reported as
`version: <Qt version> (64bit)` under "configuration files were considered
but not accepted". A test project written in `LANGUAGES NONE` has no pointer
width and will not reproduce it; set `CMAKE_SIZEOF_VOID_P` to 4 so it does.

**OS detection in headers**. The SDK identifies the OS as Kandelo in CMake
and defines `__unix__` and the Wasm architecture macro for the compiler.
Use upstream's POSIX paths and select extensions with feature-test macros.
For example, MariaDB requests `_GNU_SOURCE` so musl exposes declarations for
the GNU functions its linked probes find.

Older ports such as Qt rely on scoped compatibility defines. Those defines
must also be present when compiling consumers of their headers. See
`packages/registry/qtbase/test/build-gui-smoke.sh` for the existing Qt contract.

**Baked install prefixes**: A library that records its configure-time
`CMAKE_INSTALL_PREFIX` writes the resolver's staging directory — whose name
carries the builder's PID — into the shipped artifact, so two builds of the
same source differ. Configure against the guest path the code will run under
and relocate at install time with `cmake --install --prefix`, then assert the
staging path is absent before the recipe exits. Qt does this through
`qt_prfxpath` in `libQt6Core.a`; fontconfig and gdk-pixbuf did it through
`--with-templatedir` and `--localedir`.

### OSS playback with `/dev/dsp`

Kandelo's standard low-level audio API is OSS `/dev/dsp`, backed by the generic
PCM stream core. Do not enable ALSA or copy Linux `/dev/snd` headers into a
port. Only root and the group `audio` may open it
([groups](#keyboard-pointer-clipboard-sound-and-screen)).
Direct users include `<sys/soundcard.h>`, open `/dev/dsp` with
`O_WRONLY`, negotiate an advertised format/rate/channel count, and use
blocking `write()` or `poll(POLLOUT)` plus nonblocking writes. See the exact
[ioctl matrix](posix-status.md#oss-playback-compatibility).
Every `open()` is its own stream, as with FreeBSD's virtual channels: other
programs may play at the same time, and each stream keeps its own format,
buffer, delay and drain. The kernel mixes them at full scale; there is no
per-stream volume ioctl yet. The header names the standard mixer controls
(`SOUND_MIXER_WRITE_PCM` and the rest), so programs that use them compile;
`ioctl()` refuses those requests with `ENOTTY`. Up to 16 streams may be open at once; past that `open()` fails with
`EBUSY`, which SDL's enumeration treats as a busy device.
Writes are a continuous byte stream, so an application may split a PCM frame
across calls. `SNDCTL_DSP_SYNC` and final close pad a terminal partial frame
with format silence and wait for it to reach the audio clock.

Upstream SDL needs no DSP-backend source changes. The registry packages build
the official releases with only their OSS audio backend:

```bash
cargo xtask build-deps resolve sdl2
cargo xtask build-deps resolve sdl3
```

For an external SDL2 build, retain the equivalent of:

```bash
wasm32-kandelo-configure \
  --enable-static --disable-shared \
  --enable-audio --enable-oss \
  --disable-alsa --disable-pulseaudio --disable-pipewire \
  --disable-jack --disable-sndio
```

SDL2 2.32.x needs the Kandelo package's platform-classification patch to
recognize `wasm32-unknown-kandelo-musl` as a Unix target. Refresh its bundled GNU
config scripts as described in the [SDK guide](sdk-guide.md#autoconf-projects).

For SDL3, configure a truthful Kandelo CMake toolchain and retain:

```bash
cmake -S SDL -B build \
  -DCMAKE_TOOLCHAIN_FILE=/path/to/kandelo-toolchain.cmake \
  -DSDL_STATIC=ON -DSDL_SHARED=OFF \
  -DSDL_UNIX_CONSOLE_BUILD=ON \
  -DSDL_AUDIO=ON -DSDL_OSS=ON \
  -DSDL_ALSA=OFF -DSDL_PULSEAUDIO=OFF -DSDL_PIPEWIRE=OFF \
  -DSDL_JACK=OFF -DSDL_SNDIO=OFF
```

The registry's SDL3 patch only teaches its platform detector that Kandelo is
Unix; its OSS backend is also unmodified. Do not claim Linux or Emscripten as
the target to make feature detection pass.

At runtime the default path is already `/dev/dsp`. Set
`SDL_AUDIODRIVER=dsp` when a deterministic backend choice is needed (tests,
headless runners, or images that may gain another driver later). SDL also
honors its upstream device-path overrides (`AUDIODEV`, and `SDL_PATH_DSP` in
SDL2). Playback supports U8/S16_LE/S16_BE, mono/stereo, and 8–192 kHz. SDL2's
backend is paced primarily by blocking `write()`; SDL3 additionally waits on
truthful `SNDCTL_DSP_GETOSPACE` results. Capture/duplex opens fail with
`ENOTSUP`, so do not advertise recording support in application UI.

The reusable `sdl2-mixer` library package enables upstream's bundled WAVE,
Vorbis, FLAC, and MP3 decoders. Its configure step uses a relative source
path so upstream filename filters cannot match a workspace or temporary
build directory. Freeciv and the unmodified `playwave` sample share this
library rather than rebuilding private copies.

The host audio integration suite also builds SDL_mixer 2.8.2's upstream
`playwave` example unchanged and runs it with `SDL_AUDIODRIVER=dsp`. It checks
44.1 kHz signed-16 stereo and 22.05 kHz unsigned-8 mono WAVs byte-for-byte at
the device, including negotiated fragment geometry, the SDL2 OSS
ioctl sequence, complete drain, and zero discarded data.

### Keyboard, pointer, clipboard, sound and screen

Only root and members of the groups `input`, `audio` and `video` may open these
devices ([which group has which](architecture.md#who-may-open-the-devices)). For
others `open` fails with `EACCES`. `maker` is in all three, so programs started
from a terminal can open them.

A program of another user should say why it plays nothing. SDL2 does not: it
finds no device that it can open and reports `dsp: No such audio device`, not
`Permission denied`.

- A service that needs them runs as a user who is in the group. The image adds
  the user to the group's line in `/etc/group`.
- A program that a page or a Node.js program starts with `uid` needs
  `groups: Object.values(DEVICE_GROUPS)` (from `@kandelo/host`), or starts through
  `login`.
- To let every program in, start the computer with `deviceAccess: "everyone"`. An
  image cannot ask for this. Its root can run `chmod 666` for a single device.
- An image with an `/etc/group` of its own needs all three lines. `configureDemoLogin`
  (`images/vfs/lib/demo-login.ts`) adds them.

### GL programs

The SDK sysroot's `libEGL.a` and `libGLESv2.a` are the Rust driver
(`crates/kandelo-gl`; see the SDK guide, "Sysroot platform libraries"). A
GL package links `-lEGL -lGLESv2` (or `pkg-config egl glesv2`) like any
other library and needs no dependency for the driver. A shared library that
calls EGL or GLES depends on `kandelo-gl` instead
([why](sdk-guide.md#the-gl-driver-as-a-shared-library)). The driver is not a
global package input, so a package that links it declares its inputs in
`build.toml` (`cargo:kandelo-gl`, `crates/kandelo-gl/build-archive.sh`,
`sdk/rust/wasm32-unknown-kandelo.json`, `scripts/build-gl-driver.sh`,
`scripts/write-graphics-pkgconfig.sh`) unless it reaches GL through a
dependency that already declares them, such as `sdl2` or `wlroots`. The
resolver refuses a program that imports `kandelo.kgpu.v2` without that
declaration, so a driver edit always re-keys the packages that link it. Run
`scripts/check-kgpu-gl-imports.py` on each linked GL program, and declare
the check and `abi/program-extensions.json` (which it reads) as build
inputs, so a change to either re-keys the package. EGL and GLES are
wasm32 only.

A GL program runs in its computer's memory group, so it shares memory with
every other program there, and they must trust one another
([kgpu security model](architecture.md#security-model)).

### Keyboard and pointer for games

A game has to know when a key goes down and when it comes up. A terminal carries
characters only. Choose by where the program draws:

| The program | How it gets keys |
|---|---|
| draws on the bare screen (`/dev/fb0`, KMS) | reads evdev: `/dev/input/event0` for the keyboard, `/dev/input/event1` for the pointer. SDL2 does this by itself. The program's user needs the [groups of these devices](#keyboard-pointer-clipboard-sound-and-screen). |
| is a window on a desktop | from the desktop, over Wayland |
| already switches its terminal's keyboard mode (`KDSKBMODE`), as fbDOOM does | leave it; the mode works while the program owns `/dev/fb0` |
| runs inside a terminal window | characters only, no releases |

evdev comes from Linux; FreeBSD and DragonFly BSD have it too. The key codes of
the terminal mode are Linux's own. Do not add that mode to a program that does not
have it.

A program that draws on `/dev/fb0` and reads evdev must also keep its keys out of
its terminal, or everything typed in the game lands in the shell afterward: set
`KDSKBMODE` to `K_OFF` while it runs, and back when it ends. A program that draws
through KMS, as SDL2 does here, need not: its keys never go to a terminal.

### Step 3: Test it

```bash
npx tsx examples/run-example.ts /path/to/program.wasm [args]
```

## Porting Zig software

Use the patched Zig from the Kandelo dev shell. Programs built with Zig's
standard target options select the guest with `zig build -Dtarget=wasm32-kandelo-musl`.
Build scripts that assemble their own target query can set the OS tag to
`.kandelo` and the ABI to `.musl`. Select the portable POSIX or libc paths
when reviewing an application's OS checks.

Zig delegates the executable link to `wasm32-kandelo-cc` so Kandelo's startup,
ABI stamp and link policy stay in the SDK driver. The delegation and its
revisit criteria are described in the [Zig SDK guide](sdk-guide.md#zig-programs).
Install executables through the usual package helpers so the declared fork
policy is applied. Zig objects lack `kandelo.calltypes` facts, and the
instrumenter has the same function-pointer conversion gap as for Rust.
Record test failures as platform feedback and trace missing POSIX behavior
through the SDK, libc and kernel.

## Shipping man pages

When porting software, give every command the image installs a man page,
shipped as a lazy reference in the image that carries the port. Take the
first of these that exists:

1. upstream's troff pages, including ones its configure or make fills in;
2. the pages upstream's own documentation build generates (managen,
   texi2pod and pod2man, scdoc, AsciiDoc, xmlto);
3. for a program with no upstream manual, a page made by help2man from
   what the program prints for `--help` and `--version` running inside
   Kandelo.

Never write, paraphrase or copy a page from the host, and never use a
lower tier to avoid work a higher one needs. If the third tier does not
produce a readable page, leave the command in the gap list below with the
reason rather than editing the result.

The shell convention is a separate `<program>-docs` package with a
declared `<program>-docs.zip` output, registered as a lazy archive.

For upstream pages, the docs package pins the program package's own
`version`, source `url` and `sha256`, so its pages come from the release
that built the installed binary.
`tests/package-system/package-docs-source-parity.test.ts` fails if the two
drift, which is what makes a separate package safe: a version bump of the
program cannot leave the manual describing an older release. Its build
script is a page list on top of `scripts/install-package-man-pages.sh`
(`packages/registry/xz-docs/` is a typical example):

- `kandelo_man_pages_stage_source "$HERE"` stages the pinned, verified
  source.
- `install_package_man_pages <docs-pkg> "$SRC" <spec>...` stages each page
  and installs the ZIP. `relpath[:name]` copies a page (the section comes
  from the destination name); `alias.1=page.1` adds a symlink for a command
  the image installs under a second name, such as `unxz` for `xz`;
  `+dir` links every page staged before it into another man tree, for a
  program that looks pages up in its own directory (`npm-docs` links npm's
  pages into `/usr/lib/npm/man` for `npm help`; `npm help` itself
  does not run yet, because it loads `node:readline/promises`, which
  Kandelo's node does not provide).
- `kandelo_man_pages_substitute <in> <out> <token=value>...` fills in a
  page template the way upstream's own build does (`grep.in.1`,
  `php.1.in`). Take each value from the program package's configure flags
  and say which flag in a comment. A page upstream generates with a
  separate documentation toolchain is not a substitution; see the next
  item.
- A page upstream generates during its own build comes from upstream's
  generator, run over the pinned source. The generators come from the dev
  shell (`flake.nix`): scdoc (`kandelo_man_pages_scdoc`, as in
  `sway-docs`), asciidoc and xmlto with DocBook (`dbus-docs`, and
  `git-docs` through git's own `Documentation/Makefile`), Sphinx over
  LLVM's command guide (`clang-docs` and `rust-coverage-tools-docs`, both
  through `scripts/llvm-command-guide-man-pages.sh`) and ronn
  (`espeak-ng-docs`). A docs recipe declares each one as a `[[host_tools]]`
  entry. Add a missing generator to the dev shell rather than vendoring
  it. A tool that only reaches the dev shell through another package's
  dependencies is not declared: `./run.sh setup`, `local-build` and
  `partial` leave it off a package build's `PATH`. A generator that
  stamps a date gets the release's date from
  `kandelo_man_pages_release_date`, because the dev shell pins the build
  clock to 1980.
- When configure decides what a page says (paths, defaults, enabled
  components), the docs package runs upstream's configure with the
  program package's own flags, kept in one file both recipes source
  (`packages/registry/ffmpeg/configure-flags.sh`,
  `packages/registry/sudo/configure.sh`). Where only a few values matter,
  the docs recipe checks that the program recipe still passes them
  (`foot-docs`, `dbus-docs`, `ncurses-docs`).

Ship pages for commands declared in `images/rootfs/packages.kandelo-manifest`
or the relevant section of the shell manifest. Name pages explicitly
rather than globbing, because tarballs carry translations, changelogs that
end in `.1`, and pages for tools that are not built. A file listing does
not identify installable troff source: `less` keeps it in `less.nro` and
ships `less.man` preformatted, `vim` is the reverse, and `grep` and `file`
pages are generated from templates. Render every page through `man` before
shipping it.

For the third tier, `kandelo_man_pages_capture_help` boots the declared
`kernel` and `rootfs` with the files a spec names
(`images/vfs/scripts/capture-help-output.ts` documents it) and records
each command's output; `kandelo_man_pages_help2man` lays it out. A docs
package of this kind declares the in-repository source (as
`coreutils-docs` does), depends on the program's package, `kernel` and
`rootfs`, and names every program the capture executes: the base rootfs
keeps programs as lazy files the capture cannot fetch, so a script's
interpreter is named too (`composer-docs` names bash for its `#!/bin/sh`
launcher). `redis-docs` is a typical example. `lsof-docs` is a special
case: lsof is Kandelo's own implementation, and its page is written for
it. `proc-docs` is the same kind of page, for the kernel's `/proc` files.

Kandelo's own commands get their pages the same way, from `--help` that
Kandelo writes for them. Each answers `--help` on standard output with a
`Usage:` line, a blank line, a one-line summary (the page's NAME line), a
blank line, then the description and GNU-style options; and `--version`
with exactly `NAME (Kandelo PACKAGE) VERSION`, the package that installs
it and that package's version. Both are checked before the command does
anything else, so a daemon or display client can answer them without a
display. `kandelo_man_pages_own_commands` captures a list of such
commands, checks those formats, and dates their pages with Kandelo's
reference time; `fbdoom-docs` is a typical example.

- Stage pages as `share/man/man<section>/<name>.<section>` inside the
  archive, and mount it at `/usr/`, yielding
  `/usr/share/man/man<section>/<name>.<section>`. Preserve page aliases and
  any included man-page sources so lookup and rendering work.
- For recipes that only copy pages, substitute literal template values,
  and write archives, declare `[build].toolchain = "none"`. The resolver
  removes SDK paths and excludes automatic compiler/sysroot inputs from
  their keys. This is a reviewed input contract with a PATH check, not a
  sandbox; see [package management](package-management.md#cache-key-hashing).
- Use `images/vfs/scripts/create-deterministic-zip.sh`, declare the ZIP
  output with `fork_instrumentation = "disabled"`, and install it through
  `install_local_binary`. Honor the normal resolver work/output roots,
  verified-source, dependency and build-input contracts. Do not copy the
  reference packages' old ABI values or source metadata.
- For the shell, lock the docs dependency in
  `packages/registry/shell/package.toml` and declare its ZIP in
  `images/vfs/manifests/shell/shell.kandelo-manifest`. Use `lazy-archive` with
  `package=` set to the producer and `base=/usr`. An existing runtime bundle may carry the pages when it owns
  those paths.
  Then add the docs package to `man-index`'s `depends_on` (see "The man-page
  index" below).
- Select the docs package explicitly when testing a partial image; selecting
  the program alone does not select a separate docs archive. Include the
  man viewer (`mandoc-browser-bundle` in the shell) and verify
  `MANPAGER=cat man <section> <name>` renders the packaged page through lazy
  loading without requiring an additional pager package.
  `host/test/man-shell-lazy-archive.test.ts` renders every page of every
  docs archive in the image through `man` on the Node host; exercise
  browser lookup as well for a shipped port.

The [lazy-archive contract](#shipping-runtime-files-the-lazy-archive-pattern)
below applies to these docs bundles too, even for a single small man page.

### Commands without man pages

Some commands in an image have no page: no upstream page exists, and no
generator or `--help` output can produce a faithful one. `man` then reports
`No entry for <name> in the manual`, which is the truthful answer. Say why
in a `README.md` in the package that installs the command
(`packages/registry/<name>/README.md`), so the reason stays with the package
and goes away with it.

### The man-page index

`whatis`, `apropos` and `man -k` search `/usr/share/man/mandoc.db`, which
the `man-index` package builds with `makewhatis` over every docs package's
pages. It is a lazy file, fetched the first time `man` runs. A new docs
package must also be added to `man-index`'s `depends_on`;
`package-docs-source-parity.test.ts` fails until it is. The shell builder
refuses to include the index in an image that lacks any of the docs
packages it covers, so a partial image either selects them all or leaves
`man-index` out. Without the index, mandoc 1.14.6 prints
`outdated mandoc.db lacks <name>(<section>) entry, run makewhatis
/usr/share/man` on standard error each time `man` finds a page; the page
itself still renders.

## Shipping runtime files: the lazy-archive pattern

Many ported programs depend on a tree of read-only runtime files at execution time - vim's syntax and indent scripts, NetHack's `nhdat`, Python's stdlib, ncurses terminfo, and so on. **Use the lazy-archive pattern to deliver them.** It is the canonical approach for Kandelo browser UI images and retained browser labs that need on-demand runtime files.

Two alternatives exist and should be avoided unless you have a specific reason:

- **Baking files directly into the VFS image** inflates the demo's initial download even when the program is never launched.
- **Per-file lazy registration** (`registerLazyFile`) works for a binary or two but scales badly to thousands of small files because each file issues its own HTTP request on first access.

### When to use it

Any time a ported program needs more than a handful of runtime files that together exceed a few hundred KB. The binary itself can (and usually should) go into the same archive — vim's `vim.zip` contains both the wasm binary and the runtime tree.

### How it works

At image-build time, `KandeloImageFs.registerLazyArchive({ url, entries, mountPrefix })` (`images/vfs/lib/kandelo-image-fs.ts`) validates every member path of a ZIP's central directory, creates deferred inodes under `mountPrefix`, and records the archive URL. On first read of a member the kernel fetches the archive and decodes the requested member. A persistent rootfs can read the compressed object through bounded positioned reads. `stat` alone never downloads content.

The package ZIPs use Zstandard (ZIP method 93) for regular files. Directory
records and symlink targets are stored. `registerLazyZstdFile` serves one
guest file from a standalone `.zst` asset containing one Zstandard frame.
It declares the decoded file size and mode and verifies the compressed bytes
with the same SHA-256 check as the ZIPs. Compress both forms at Zstandard
level 19, which needs more build time than level 9 but makes downloads about
a tenth smaller. Its 8 MiB decoder window is the most the kernel accepts, so
do not use a higher level or `--long`: `cargo xtask vfs-image` refuses to
record a download with a larger window. The Node interpreter uses `spidermonkey-node.wasm.zst`. Its native
helpers are in `node-native.zip`, and the npm and npx launchers and modules
are in `npm.zip`. Both launchers use `/usr/bin/node`.

The URL a shell archive records is its package-mirror path in the
`kandelo-lazy:` grammar, such as `kandelo-lazy:programs/wasm32/vim.zip`,
derived from the spec's `resolverPath` (`shellLazyArchiveAddress`). The host
resolves it when the kernel asks for it: an address in the image-owned
grammar resolves to its package member under the
deployment's lazy-asset directory (`resolveImageOwnedLazyAsset` in
`host/src/vfs/vfs-asset-group-reference.ts`), a URL in `lazyFiles.urlMap` uses the
mapped address, and any other relative URL resolves against `lazyFiles.urlBase`
(the deployment's base URL by default). The image itself
is never rewritten. When the image records a digest for the fetched bytes, the
kernel checks it before the bytes become file contents, and a failed fetch surfaces as an I/O error on the read that needed
it rather than as a zero-byte file.

### Build-side contract

A porter producing a lazy-archive-backed program creates three things:

1. **`packages/registry/<program>/build-<program>.sh`** — cross-compiles the wasm binary into `packages/registry/<program>/bin/<program>.wasm`.
2. **`packages/registry/<program>/bundle-runtime.sh`** (only if the source tree already has runtime files that need trimming) — copies the minimal runtime tree into `packages/registry/<program>/runtime/`.
3. **A declared `<program>-browser-bundle` package output** — its build script stages `bin/<program>` and `share/<program>/…` into `<program>.zip`, and its `package.toml` declares that ZIP as the output. Paths inside the archive are relative (e.g. `bin/vim`, `share/vim/vim91/syntax/c.vim`), and the mount prefix chosen at registration time (usually `/usr/`) turns them into absolute VFS paths.

The VFS-image package depends on that bundle package and resolves its exact
`programs/wasm32/<program>.zip` output. It must not run the ZIP builder again:
the package output is the one distribution identity that both the image
composer and the eventual Node/browser fetch consume.

Bundle builders must create the archive through
`images/vfs/scripts/create-deterministic-zip.sh`. The helper gives independent
package and image builds the same byte identity by sorting entry paths,
normalizing distribution modes and ZIP-compatible timestamps, and stripping
host-specific extra fields. Use `python3.14 images/vfs/scripts/extract-deterministic-zip.py`
when a build recipe needs to unpack a package ZIP with Unix modes and symlinks.
The Kandelo dev shell provides Python 3.14 with method 93 support. The guest
`unzip` command also reads method 93, including the downloadable Rust SDK. Both the
bundle wrapper and every helper that
determines its bytes belong in the bundle package's `build.toml` `inputs`.

Programs whose runtime files are small enough to version in-tree (NetHack's `nhdat` after DLB packing, for instance) can skip step 2 and have the zip script pull directly from the build's `out/` directory.

### Registration

`images/vfs/scripts/shell-lazy-archives.ts` and the shell package are the
reference example:

```typescript
const archive = registerDeclaredShellLazyArchive(
  fs,
  SHELL_LAZY_ARCHIVE_SPECS[0],
  resolveVfsArtifact,
);
```

The call resolves `vim-browser-bundle`'s declared `vim.zip`, reads those bytes
once for central-directory indexing and hashing, and creates `/usr/bin/vim`
and `/usr/share/vim/vim91/...` as stubs inside the shell VFS. The Kandelo UI
does **not** need a matching `registerLazyFiles` entry for the binary - the
stub from the archive is enough, and the browser app needs no entry either:
deployments serve whatever the built image references. The archive's address
is derived from its `resolverPath`, so a new archive needs no entry anywhere
else; `tests/package-system/shell-lazy-url-resolution.test.ts` checks that
every declared address resolves to its package member.

The spec's `dependency` is the package that owns the archive. A
[partial image](package-management.md#partial-images) installs the archive
only when that package is selected, so the attribution must be exact.

### When you also want `/bin/<program>` symlinks

Create image-level aliases in the image's manifest, not inside the archive.
`images/vfs/manifests/shell/shell.kandelo-manifest` links `/usr/bin/vi` to Vim
and names the package that owns it (`package=vim-browser-bundle`), so a partial
image without it gets no dangling link. Package-owned links that are part of a program's runtime may remain
inside its archive; the deterministic ZIP helper preserves them and the
registrar validates every member path and link target before adding anything
to the VFS.

### Reference implementation

Vim:

- `packages/registry/vim/build-vim.sh` — cross build.
- `packages/registry/vim/bundle-runtime.sh` — minimal runtime tree.
- `packages/registry/vim-browser-bundle/` — declared `vim.zip` package output.
- `images/vfs/scripts/shell-lazy-archives.ts` — resolve, validate, index, and hash the exact package output.
- `packages/registry/shell/` — direct consumer of the bundle dependency.
- `apps/browser-demos/pages/kandelo/kernel-host/live-setup.ts` - rewrites lazy archive URLs when loading image-backed gallery entries.

Follow the same layout for new ports; reviewers will expect it.

## Creating a Node.js Runner

The simplest way to run a Wasm program is with `examples/run-example.ts`. For custom runners, use `NodeComputer`.

```typescript
import { readFileSync } from "node:fs";
import { NodeComputer } from "@kandelo/host"; // here: "../host/src/node-kernel-host"

const host = new NodeComputer({
  onStdout: (_pid, data) => { process.stdout.write(data); },
  onStderr: (_pid, data) => { process.stderr.write(data); },
});
// "default" is the image that comes with Kandelo. It can also be the bytes of
// an image, { file: path }, or "host": then programs see the files of the host system.
await host.start({ from: "default" });

// A program is a path in the computer, or its bytes.
const { pid, exit } = await host.spawn(readFileSync("program.wasm"), ["program"]);
process.exitCode = await exit;
await host.destroy();
```

`start` and `spawn` are the same as in the
[browser](#browserkernel-api). The options of the constructor are about the
computer: its memory, its network and the host directories that it mounts.

## What The Host Package Gives

The package `@kandelo/host` runs Kandelo in an application of your own. These
lists are complete: what they do not name is internal and can change at any
time. `host/test/kernel-authority-boundary.test.ts` compares them with the code.

An embedder cannot show graphics yet; one small display interface is to come.

### Paths

| Path | What it is |
|---|---|
| `@kandelo/host` | Kandelo for Node.js, or for the browser if your bundler asks for that |
| `@kandelo/host/browser` | Kandelo for the browser. It is a module without imports, so a page can also load it without a bundler. |
| `@kandelo/host/kernel.wasm` | The kernel |
| `@kandelo/host/rootfs.kandelo-disk` | The image that comes with Kandelo |
| `@kandelo/host/package.json` | For tools |

The browser's part starts Workers from files beside it and loads the kernel and
the image with addresses relative to itself (`new URL(..., import.meta.url)`).
A server must give all files of the package from one directory, and the page
needs [cross-origin isolation](browser-support.md#required-http-headers).

### Names

| Name | What it is |
|---|---|
| `NodeComputer` | A computer in a Node.js process |
| `BrowserComputer` | A computer in a page |
| `DEVICE_GROUPS` | The IDs of the groups `input`, `audio` and `video`, for `groups` of `spawn` ([what they open](architecture.md#who-may-open-the-devices)) |

The rest are types: `BrowserComputerOptions`, `BrowserCorsProxyConfig`,
`BrowserImageSource`, `BrowserStartOptions`, `GuestTcpConnection`,
`HostDiagnostic`, `HttpRequest`, `HttpResponse`, `ImageIntegrity`,
`ImageSource`, `LazyFiles`, `NodeComputerOptions`, `NodeImageSource`,
`NodeStartOptions`, `SavedComputer`, `SdkToolDecision`,
`SdkToolDelegationOptions`, `SpawnOptions`, `StartOptions`,
`VfsDirEntrySnapshot`.

### Methods

| Method | Where | What it does |
|---|---|---|
| `start` | both | Starts the computer from an image or a saved disk |
| `spawn` | both | Runs a program, a file of the computer or its bytes |
| `signalProcess` | both | Sends a signal to a process; 9 ends it |
| `appendStdinData` | both | Gives a program more input |
| `setStdinData` | both | Gives a program all of its input |
| `ptyWrite` | both | Types into a program's terminal |
| `ptyResize` | both | Changes the size of a terminal |
| `ptyClose` | both | Closes a terminal: its program gets `SIGHUP` |
| `onPtyOutput` | both | Gives what a program writes to its terminal, also what it wrote before this call |
| `readFileFromVfs` | both | Reads a file |
| `readDirFromVfs` | both | Lists a directory, with sizes, modes and owners |
| `writeFileToVfs` | both | Makes or replaces a file |
| `unlinkFileFromVfs` | both | Removes a file |
| `whenListening` | both | Waits until a program listens on a port |
| `connectToGuest` | both | Connects to a server in the computer |
| `fetchInKernel` | both | Sends an HTTP request to a server in the computer |
| `exportBootableImage` | both | Saves the computer as an image that starts anywhere |
| `destroy` | both | Ends the computer |
| `getPersistenceShutdownFailure` | both | After `destroy`: why a saved computer may lack its last changes |
| `resumeAudio` | browser | Lets programs be heard, in the handler of a click |

### Options of the constructor

| Option | Where | What it says |
|---|---|---|
| `maxWorkers` | both | How many programs of the largest size may run at once |
| `maxProgramMemoryBytes` | both | How large the memory of one program may become |
| `deviceAccess` | both | `"groups"`, or `"everyone"` to let every program use the [keyboard, clipboard, sound and screen](architecture.md#who-may-open-the-devices) |
| `onHostDiagnostic` | both | Gets messages of Kandelo itself that are no output of a program |
| `onStdout` | both | Gets what programs write to standard output |
| `onStderr` | both | Gets what programs write to standard error |
| `enableTcpNetwork` | Node.js | Programs reach the network of the host system over TCP |
| `enableUdpNetwork` | Node.js | And over UDP |
| `publishTcpListeners` | Node.js | Servers in the computer can be reached from the network of the host system |
| `extraMounts` | Node.js | Directories of the host system that programs see. Nobody is told when [programs outside Kandelo change them](architecture.md#changes-that-outside-programs-make-are-not-reported) |
| `sdkToolDelegation` | Node.js | [Compilers run natively](sdk-guide.md#turning-it-on) |
| `corsProxy` | browser | A proxy through which programs reach other sites |

### Options of `start`

| Option | Where | What it says |
|---|---|---|
| `from` | both | The image: `"default"`, bytes or a file; `"host"` on Node.js for the files of the host system; `"disk"` in a browser for a saved computer |
| `kernel` | both | The kernel's file, if not the one of the package |
| `nosuid` | both | Ignore set-user-ID and set-group-ID bits in the image |
| `lazyFiles.urlBase` | both | Where relative addresses in the image begin |
| `lazyFiles.assetDirectory` | both | Where a site serves files of packages |
| `savedComputer.name` | both | Keeps the files on a disk with this name |
| `savedComputer.mustExist` | both | Fail if there is no such disk |

### Options of `spawn`

| Option | Where | What it says |
|---|---|---|
| `env` | both | The environment, as `NAME=value` |
| `cwd` | both | The working directory |
| `uid` | both | The user ID |
| `gid` | both | The group ID |
| `groups` | both | The IDs of its other groups, at most 32. None if it is missing: `spawn` does not read `/etc/group`, as `login` does |
| `stdin` | both | The program's input, or `"open"` to give it later |
| `pty` | both | Run on a terminal, and listen to it with `onPtyOutput` |
| `ptyCols` | both | The terminal's first width |
| `ptyRows` | both | The terminal's first height |

An option with another name is an error.

Start a program with `pty` only if you listen to it. While 64 KiB of its output
are unread, the program waits, as on macOS, the BSDs and Linux. If you do not
want the output, say so:

```ts
computer.onPtyOutput(pid, () => {});
```

### What is not in the package

Behind each computer is much more, such as displays, the Inspector's data,
network sessions and counters for tests. Code in this repository gets it with
`internals(computer)` (`host/src/owner/internals.ts`), and
gives internal options as the second argument of the constructor. Add a member
to the classes, and to the lists above, only if somebody outside needs it: each
is a promise.

## Browser UI Integration

The browser UI uses `BrowserComputer` from `host/src/owner/browser/computer.ts`, which handles the browser kernel worker, process lifecycle, and filesystem in a browser-friendly API. Our own pages also use what is [behind it](#what-is-not-in-the-package). The product UI lives under `apps/browser-demos/pages/kandelo/`, retained browser labs live under `apps/browser-demos/pages/`, and the host runtime itself is maintained under `host/src/` beside the Node.js host.

### Lab page setup

Standalone browser lab pages, such as the Network lab, live in `apps/browser-demos/pages/<name>/`. Each page has:

```
pages/<name>/
  index.html    # Page HTML
  main.ts       # Page logic (TypeScript, bundled by Vite)
```

Register the page in `apps/browser-demos/vite.config.ts`:

```typescript
build: {
  rollupOptions: {
    input: {
      // ... existing pages
      "my-demo": path.resolve(__dirname, "pages/my-demo/index.html"),
    },
  },
},
```

Do not add standalone package demos here by default. New browser-facing
software should normally be exposed through a repository-defined Kandelo UI
gallery preset or a direct VFS image link.

### Minimal browser lab

**index.html**:
```html
<!DOCTYPE html>
<html lang="en">
<head>
  <meta charset="UTF-8">
  <meta name="viewport" content="width=device-width, initial-scale=1.0">
  <title>My Demo</title>
  <style>
    #output {
      background: #1e1e1e; color: #d4d4d4; padding: 1rem;
      white-space: pre-wrap; min-height: 200px; font-size: 0.85rem;
    }
    .stderr { color: #f48771; }
  </style>
</head>
<body>
  <h1>My Demo</h1>
  <button id="run">Run</button>
  <pre id="output"></pre>
  <script type="module" src="./main.ts"></script>
</body>
</html>
```

**main.ts**:
```typescript
import { BrowserComputer } from "@host/browser-kernel-host";
import myProgramUrl from "../../../../path/to/program.wasm?url";

const output = document.getElementById("output") as HTMLPreElement;
const runBtn = document.getElementById("run") as HTMLButtonElement;
const decoder = new TextDecoder();

function appendOutput(text: string, cls?: string) {
  const span = document.createElement("span");
  if (cls) span.className = cls;
  span.textContent = text;
  output.appendChild(span);
}

runBtn.addEventListener("click", async () => {
  runBtn.disabled = true;
  output.textContent = "";

  const programBytes = await fetch(myProgramUrl).then(r => r.arrayBuffer());

  const kernel = new BrowserComputer({
    onStdout: (_pid, data) => appendOutput(decoder.decode(data)),
    onStderr: (_pid, data) => appendOutput(decoder.decode(data), "stderr"),
  });

  // Fetches the kernel wasm and the canonical rootfs image automatically.
  await kernel.start({ from: "default" });

  const { exit } = await kernel.spawn(programBytes, ["my-program", "--arg"]);
  appendOutput(`\nExited with code ${await exit}\n`);
  runBtn.disabled = false;
});
```

### BrowserComputer API

```typescript
const kernel = new BrowserComputer({
  maxWorkers?: number,         // Processes of the largest size that fit into the default memory budget (default: 4)
  maxProgramMemoryBytes?: number, // How large one program may become (default: 1 GiB; 256 MiB in WebKit)
  onStdout?: (pid: number, data: Uint8Array) => void,
  onStderr?: (pid: number, data: Uint8Array) => void,
  onHostDiagnostic?: (diagnostic) => void, // Messages of Kandelo itself
  corsProxy?: BrowserCorsProxyConfig,      // Lets programs reach other sites
});

// Start the computer. The kernel owns the filesystem from here on.
await kernel.start({
  // The image that comes with Kandelo, the bytes of one, or a file in the
  // browser's storage.
  from: "default" | Uint8Array | ArrayBuffer | { file: FileSystemFileHandle },
  kernel?: ArrayBuffer,           // The kernel, if not the one that comes with it
  savedComputer?: { name },       // Keep the files on a disk with this name
  lazyFiles?: { urlBase?, assetDirectory? }, // Where files are that the image only names
  nosuid?: boolean,
})

// Change files between process spawns (served by the kernel's filesystem)
await kernel.writeFileToVfs("/data/config.txt", data, 0o644)
await kernel.readFileFromVfs("/data/config.txt")
await kernel.unlinkFileFromVfs("/data/config.txt")

// Run a program: a path in the computer, or its bytes. This resolves when it has
// started; `exit` is a promise of its exit status.
const { pid, exit } = await kernel.spawn(program, argv, {
  env?: string[],
  cwd?: string,
  // All of the input, or "open" to give it later. Without it the program finds
  // the end of its input at once.
  stdin?: Uint8Array | "open",
  pty?: boolean,          // Allocate a PTY for this process
})

// Stdin operations. Host stdin is a kernel pipe on fd 0, so children that
// inherit fd 0 share the stream and its read offset, as on Unix.
kernel.setStdinData(pid, data)       // Write the bytes, then close (EOF)
kernel.appendStdinData(pid, data)    // Write the bytes, keep open (interactive)

// PTY operations (for terminal demos)
kernel.ptyWrite(pid, data)           // Write to PTY master
kernel.ptyResize(pid, rows, cols)    // Resize PTY
kernel.ptyClose(pid)                 // Close PTY: the program gets SIGHUP
kernel.onPtyOutput(pid, callback)    // Receive PTY output, also what came before

// Connect to a server in the computer, for clients on the page such as MySQL's
await kernel.whenListening(port)
const { readable, writable, abort } = await kernel.connectToGuest(port)

// Ask a web server in the computer, as the service worker's bridge does
const { status, headers, body } = await kernel.fetchInKernel(port, { method, url, headers, body })

// Cleanup
await kernel.destroy()
```

### Filesystem pre-population

The kernel owns the filesystem: it boots from a **VFS image** — a pre-built
binary snapshot of the filesystem — and serves `/` from it:

```typescript
import { BrowserComputer } from "@host/browser-kernel-host";

// Fetch kernel wasm and VFS image in parallel
const [kernelBuf, vfsImageBuf] = await Promise.all([
  fetch(kernelUrl).then(r => r.arrayBuffer()),
  fetch(vfsImageUrl).then(r => r.arrayBuffer()),
]);

// The main thread decodes the image and transfers the bytes; the kernel
// verifies and loads it. The page keeps no filesystem of its own.
const kernel = new BrowserComputer({ onStdout, onStderr });
await kernel.start({ from: vfsImageBuf, kernel: kernelBuf });
```

See [docs/browser-support.md](browser-support.md#vfs-images) for how to create VFS image build scripts.

For simple demos with few files, boot the canonical image and write the
files you need between spawns:

```typescript
const kernel = new BrowserComputer();
await kernel.start({ from: "default" });

// Write a config file
await kernel.writeFileToVfs("/etc/my.conf", new TextEncoder().encode("key=value\n"));

// Load a wasm binary into the filesystem (for exec)
const toolBytes = await fetch(toolWasmUrl).then(r => r.arrayBuffer());
await kernel.writeFileToVfs("/usr/local/bin/my-tool", new Uint8Array(toolBytes), 0o755);
```

Symlinks, ownership and directory trees belong in the image: build them with
`KandeloImageFs` at image-build time rather than at page load.

### HTTP bridge demos (nginx, WordPress)

For demos that serve HTTP (nginx, PHP-FPM, WordPress), a service worker intercepts browser requests and routes them to the kernel:

```typescript
import { setupServiceWorkerFetchBridge } from "../../lib/init/sw-bridge-fetch";

const SCOPE = import.meta.env.BASE_URL;

// Registers the service worker, and answers the requests that it intercepts
// from port 8080 of the computer.
const web = await setupServiceWorkerFetchBridge(
  SCOPE + "service-worker.js", SCOPE, kernel, 8080, sessionId);

// When nginx starts listening, load iframe
await kernel.whenListening(8080);
document.getElementById("frame").src = web.appPrefix;
```

The service worker (`public/service-worker.js`) handles:
- Adding COOP/COEP headers for cross-origin isolation
- Routing requests matching `appPrefix` to the kernel via MessagePort
- Cookie jar for session persistence (WordPress)

Put the worker script at the root of the deployment prefix and use its exact
script-directory scope. Do not use `Service-Worker-Allowed` to broaden a
worker to `/` or a sibling deployment. Bridge authority, cookies,
cross-origin-isolation retry state, and the lazy VFS cache belong to that one
scope. The origin-wide Kandelo theme preference is separate UI state and is
not part of the bridge or computer. See
[Directory-scoped production hosting](browser-support.md#directory-scoped-production-hosting)
for the complete hosting and troubleshooting contract.

### Interactive terminal surfaces

For shell or REPL demos, use `PtyTerminal` with xterm.js:

```typescript
import { PtyTerminal } from "../../lib/pty-terminal";
import "xterm/css/xterm.css";

const kernel = new BrowserComputer({ /* ... */ });
await kernel.start({ from: "default" });

const terminal = new PtyTerminal(document.getElementById("terminal")!, kernel);
const exitCode = await terminal.spawn("/bin/sh", ["sh"]);
```

## Browser UI Patterns

### Pattern: Simple program runner

Fetch wasm, spawn, display output. For the Kandelo UI, wire this through a gallery preset and `apps/browser-demos/pages/kandelo/kernel-host/live-setup.ts`.

### Pattern: Server with HTTP bridge

nginx, PHP-FPM, WordPress. Service worker intercepts requests, connection pump bridges to kernel. See `apps/browser-demos/pages/kandelo/kernel-host/live-setup.ts`.

### Pattern: Database with wire protocol client

MariaDB, Redis. Kernel spawns server process, main-thread client connects with `connectToGuest(port)`. See `apps/browser-demos/lib/mysql-client.ts`.

### Pattern: Interactive shell/REPL

PTY allocation, xterm.js terminal, incremental stdin. See `apps/browser-demos/pages/kandelo/panes/Shell.tsx` and `apps/browser-demos/pages/kandelo/kernel-host/live-setup.ts`.

### Pattern: Full stack (LAMP)

Multiple processes (MariaDB + nginx + PHP-FPM + WordPress), database bootstrap, filesystem pre-population, HTTP bridge. See `apps/browser-demos/pages/kandelo/kernel-host/live-setup.ts`.

## Adding a new package to the registry

A "package" is anything under `packages/registry/<name>/` with a
`package.toml`. The same shape covers static libraries (zlib,
ncurses, openssl, ...), ported programs (vim, php, redis, ...),
composite VFS images (mariadb-vfs, wordpress, shell), and source-only
extracts that other builds reach into (pcre2-source). The resolver
treats all of them uniformly — declaring a package is what gives you
the local-first source-build-and-cache flow described in
[docs/package-management.md](package-management.md).

### 1. Scaffold the directory

```
packages/registry/<name>/
    package.toml        # required — recipe (project-agnostic)
    build.toml          # required (unless source-only) — project view
    build-<name>.sh     # required — writes only resolver-owned work/output roots
```

### 2. Write `package.toml`

The **recipe** — project-agnostic identity, source pin, deps,
outputs. See `packages/registry/zlib/package.toml` (single library) and
`packages/registry/dinit/package.toml` (multi-output program with a
library dep) for canonical references; the schema reference is in
[docs/package-management.md §Schema](package-management.md#schema-packagetoml).

```toml
kind = "program"           # or "library" or "source"
name = "myprog"
version = "1.2.3"
kernel_abi = 47            # current ABI_VERSION; required for packages with a [build] block
depends_on = ["zlib@1.3.1"]   # transitive deps the resolver will pull first

[source]
url = "https://example.test/myprog-1.2.3.tar.gz"
sha256 = "<64-char lowercase hex>"

[license]
spdx = "GPL-2.0-or-later"
url = "https://example.test/LICENSE"

[build]
script_path = "packages/registry/myprog/build-myprog.sh"

# One [[outputs]] per produced file. Programs typically have 1 wasm;
# multi-output packages (dinit, mariadb, php) declare each separately.
# Layout: 1 output → flat under programs/<arch>/; ≥2 → nested under
# programs/<arch>/<name>/. Bash never hardcodes this; query via
# `xtask build-deps output-path` (or in run.sh use pkg_has_output).
[[outputs]]
name = "myprog"
wasm = "myprog.wasm"
```

`package.toml` MUST NOT carry `revision`, `[build].repo_url`, or
`[build].commit` — those are project-view fields that live in
`build.toml`. `validate_source` rejects them in `package.toml` with a
clear error pointing at the new home.

For source-only packages (`kind = "source"`), omit `[[outputs]]` and
skip `build.toml`; the resolver extracts the tarball into the cache
and exports the extracted dir as `KANDELO_DEP_<NAME>_SRC_DIR` for
consumers to reach into.

### 2b. Write `build.toml`

The **project view** — sits next to `package.toml`. Declares this
project's script path + repo + commit + revision + declared build
inputs. Source-only packages don't need one.

```toml
script_path = "packages/registry/myprog/build-myprog.sh"
repo_url    = "https://github.com/brandonpayton/kandelo.git"
commit      = "<commit at which the recipe was last touched>"
revision    = 1

# Optional: exact external repository input used by the build.
[[git_inputs]]
name       = "upstream_catalog"
repository = "https://github.com/example/catalog.git"
commit     = "<exact 40-character lowercase commit>"
```

- `revision` bumps invalidate the cached build for this package; bump
  only when output bytes legitimately change (build flag tweaks,
  fork-instrument output). Don't bump for doc-only changes.
- `commit` and `repo_url` are informational recipe provenance.
- Use `[[git_inputs]]` when output bytes depend on another Git repository.
  Do not clone it in the build script. Read the resolver-provided sealed
  checkout from `KANDELO_BUILD_GIT_<NAME>_DIR` and verify/use the paired
  `..._COMMIT`; its identity is already part of the package cache key.
- Gitlinks are rejected by default. If a pinned upstream tree requires its
  gitlinks to exist as uninitialized directories, declare the exact `tree` and
  set `allow_uninitialized_gitlinks = true` on that input. The resolver still
  requires each gitlink to be an empty real directory and every ordinary
  tracked file to be present.

### 3. Write `build-<name>.sh`

The build script's job is to keep all scratch state below the resolver-owned
work root and install exactly its declared outputs below the resolver-owned
output root. It must not write generated files into the package checkout or
publish a second local mirror itself.

```bash
#!/usr/bin/env bash
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
source "$REPO_ROOT/sdk/activate.sh"

# These private roots are created and cleaned up by the resolver.
: "${KANDELO_DEP_WORK_DIR:?resolver-owned work directory is required}"
: "${KANDELO_DEP_OUT_DIR:?resolver-owned output directory is required}"
WORK_DIR="$KANDELO_DEP_WORK_DIR"
OUT_DIR="$KANDELO_DEP_OUT_DIR"

# Consume only dependencies declared in package.toml. The DAG resolver
# authenticates and injects their exact output roots before this script runs.
: "${KANDELO_DEP_ZLIB_DIR:?declare zlib in depends_on}"
ZLIB_PREFIX="$KANDELO_DEP_ZLIB_DIR"

# Keep configure, compilation, and every other scratch file under WORK_DIR.
BUILD_DIR="$WORK_DIR/build"
mkdir -p "$BUILD_DIR"
# … typical autoconf / cmake / make flow producing
# "$BUILD_DIR/myprog.wasm", using -I$ZLIB_PREFIX/include and
# -L$ZLIB_PREFIX/lib for compile/link flags. See
# docs/package-management.md §Migrating a consumer to the cache for
# the full CPPFLAGS/LDFLAGS contract.

# The default executable policy is fork instrumentation. Install only the
# exact declared artifact; the resolver validates it before publication.
"$REPO_ROOT/scripts/run-wasm-fork-instrument.sh" \
  "$BUILD_DIR/myprog.wasm" -o "$OUT_DIR/myprog.wasm"
```

### 4. Verify locally

Try the package in a computer first, without building the whole shell.
Once the canonical shell declares its owned files and locks the dependency
in `packages/registry/shell/package.toml`, compose a partial shell carrying
the rootfs base and your selected package.

```bash
./run.sh partial shell myprog             # local-binaries/partial/shell-partial.kandelo-disk
./run.sh partial shell myprog --with-tests
./run.sh browser --partial                # boot it as its own gallery computer
```

Iterate there. The members come from the shared cache, so a fresh worktree
pays for the rootfs closure and your package, not for the whole shell. See
[Partial images](package-management.md#partial-images) for what the image
contains and what it does not prove. Build the canonical products once,
before the PR (step 5).

A large bundle most visitors never use, such as a compiler, can stay out of
the standard shell as an
[optional shell package](package-management.md#optional-shell-packages)
instead. List it in `packages/registry/shell/optional-packages.json`; a
partial shell then takes it by name, and a full build takes it with
`./run.sh local-build --with-package <name>`. Validate it both ways, on
Node and in the browser.

The package's own outputs can also be checked directly:

```bash
scripts/dev-shell.sh bash -lc '
  set -euo pipefail
  host_target=$(rustc -vV | sed -n "s/^host: //p")

  # The resolver creates private WORK/OUT roots, verifies the sole declared
  # myprog.wasm output, then publishes it into the cache and resolver view.
  cargo run -p xtask --target "$host_target" -- build-deps resolve myprog \
    --arch wasm32 --binaries-dir "$(pwd)/binaries"

  # Query the published layout; do not inspect a package-checkout bin/ directory.
  cargo run -p xtask --target "$host_target" --quiet -- \
    build-deps output-path myprog myprog.wasm
  # → myprog.wasm   (single-output, flat)
'
```

If a browser VFS product consumes the package, declare that edge in the
product manifest rather than reading `packages/registry/myprog/bin` or another
builder's work directory:

```toml
[[software.package]]
name = "myprog"
outputs = ["myprog"]
role = "runtime"
materialization = "embedded"
source_roles = []
```

That dependency entry does not itself make a product selectable. A product
also needs a VFS-producing package whose declared output filename equals the
product manifest's `output`, plus a `[[products]]` binding in
`packages/sets/local-supported.toml`. The checked-in Web Stack product is the
executable example:

```toml
# images/vfs/products/browser-web-stack.toml
id = "browser-web-stack"
output = "web-stack-vfs.kandelo-disk"
```

```toml
# packages/registry/web-stack-vfs/package.toml
name = "web-stack-vfs"

[[outputs]]
name = "web-stack-vfs"
wasm = "web-stack-vfs.kandelo-disk"
fork_instrumentation = "disabled"
```

```toml
# packages/sets/local-supported.toml
[[products]]
id = "browser-web-stack"
package = "web-stack-vfs"
manifest = "images/vfs/products/browser-web-stack.toml"
```

Exercise that registered product through the same local DAG used by other
consumers:

```bash
scripts/dev-shell.sh bash -lc '
  set -euo pipefail
  host_target=$(rustc -vV | sed -n "s/^host: //p")
  cargo run -p xtask --target "$host_target" -- local-build run \
    --set packages/sets/local-supported.toml \
    --source-cache-root "$HOME/.cache/kandelo/source-only" \
    --output-root "$PWD/local-binaries/source-only-v1" \
    --product browser-web-stack \
    --jobs 16
'
```

Before calling the browser integration complete, select the product through
the consumer registry and build the production app with a non-root prefix such
as `VITE_BASE=/candidate-b/`. Serve that output at `/candidate-b/` and verify
its product URL, service-worker scope, bridge route, and authenticated VFS
group remain beneath that prefix. The exact production commands and complete
group handoff are documented in
[Browser Support](browser-support.md#directory-scoped-production-hosting).

### 5. Open a PR

CI source-builds the affected packages from the recipe and runs the test
suites against them, exactly as a local build does. Package resolution is
local-first: there is no binary staging release, index, or durable ABI
release to publish or fetch. A new or changed recipe invalidates the
package's cache key, so CI (and every developer) rebuilds it from source
under the new key.

Locally, iterate against a partial image (step 4), then run
`./run.sh browser` (or `./run.sh local-build`) once to build the package
through the local SourceOnly graph and its dependent canonical VFS
products, and verify the result there before opening the PR.

Include reader-facing news for a new port or a meaningful capability change.
Explain what people can now do inside Kandelo, where the port is available,
and how to try it; link to usage and validation evidence. Nominate significant
new workflows for automatic highlighting using the optional fragment front
matter. See [changelog writing and highlight guidance](changelog.md#write-about-what-people-can-do).

### 6. Register in `run.sh` (optional)

If users should be able to `./run.sh build <name>` or see the package
in `./run.sh status`, add a `has_<name>` / `build_<name>` pair using
the `pkg_has_output` helper. See PR #445 for the resolver-driven
pattern that derives layout from `package.toml` instead of
hardcoding it.

### Common pitfalls

- **Forgetting `kernel_abi = <current>`.** Required for packages
  with a `[build]` block on the current ABI. The parser rejects the
  manifest otherwise.
- **Hardcoding the output layout in scripts.** Multi-output packages
  go nested (`programs/<arch>/<pkg>/<out>`), single-output flat
  (`programs/<arch>/<out>`). Always query via
  `xtask build-deps output-path` — never duplicate the decision in
  bash.
- **Bumping `revision` for doc-only changes.** A revision bump
  invalidates the cache for that package and triggers a full
  re-source-build of that package and its dependents. Bump only when
  output bytes legitimately change (compiler flag tweaks,
  fork-instrument output, etc.).
- **Source-tree reads instead of declared deps.** If your build
  script reads `packages/registry/<other>/<x>-src/...`, declare `<other>`
  in `depends_on`. The resolver builds deps before you and exports
  their paths via `KANDELO_DEP_<NAME>_DIR` / `_SRC_DIR`. Hidden
  source-tree reads break on clean source-build runs.

## Existing Build Scripts

All build scripts are in `packages/registry/`. They serve as reference implementations:

| Software | Script | Build system | Notes |
|----------|--------|-------------|-------|
| DOSBox Pure | `packages/registry/dosbox-pure/build-dosbox-pure.sh` | upstream make | x86 interpreter with a POSIX/device libretro frontend; [usage, limits and optional x86-to-Wasm follow-up](../packages/registry/dosbox-pure/README.md) |
| dash | `packages/registry/dash/build-dash.sh` | autoconf | Minimal POSIX shell |
| coreutils | `packages/registry/coreutils/build-coreutils.sh` | autoconf | 50+ utilities as multicall binary |
| grep | `packages/registry/grep/build-grep.sh` | autoconf | PCRE not included |
| sed | `packages/registry/sed/build-sed.sh` | autoconf | Straightforward |
| PHP | `packages/registry/php/build-php.sh` | autoconf | CLI + FPM, depends on zlib/libxml2/sqlite/openssl |
| MariaDB | `packages/registry/mariadb/build-mariadb.sh` | CMake | Host build + cross build, Aria storage engine only |
| Redis | `packages/registry/redis/build-redis.sh` | Makefile | Custom make invocation |
| CPython | `packages/registry/cpython/build-cpython.sh` | autoconf | Sealed native-generator + target build; emits the interpreter and complete stdlib runtime closure |
| nginx | `packages/registry/nginx/build-nginx-local.sh` | custom configure | Shell-based configure script |
| SQLite | `packages/registry/sqlite/build-sqlite.sh` | custom | Single-file amalgamation |
| zlib | `packages/registry/zlib/build-zlib.sh` | custom configure | Dependency for PHP |
| libxml2 | `packages/registry/libxml2/build-libxml2.sh` | CMake | Dependency for PHP |
| OpenSSL | `packages/registry/openssl/build-openssl.sh` | custom Configure | Dependency for PHP |
| pixman | `packages/registry/pixman/build-pixman.sh` | autoconf | 0.42.2 (last autotools release), all SIMD disabled |
| utf8proc | `packages/registry/utf8proc/build-utf8proc.sh` | direct compile | Single TU, no upstream build system |
| freetype | `packages/registry/freetype/build-freetype.sh` | autoconf | png/harfbuzz/brotli/bzip2 disabled |
| fontconfig | `packages/registry/fontconfig/build-fontconfig.sh` | autoconf | libxml2 backend, gperf host tool, `ac_cv_*` RNG/statfs overrides |
| tllist | `packages/registry/tllist/build-tllist.sh` | header-only | Staged, nothing compiles |
| fcft | `packages/registry/fcft/build-fcft.sh` | meson bypass | Two TUs + three generated headers, no harfbuzz/SVG |
| foot | `packages/registry/foot/build-foot.sh` | meson bypass | Stock upstream Wayland client with ordinary shared-memory pools; the remaining patch serializes font loading while its concurrency defect is investigated |
| libffi | `packages/registry/libffi/build-libffi.sh` | in-tree | Kandelo implementation, not the upstream library: gen-dispatch.sh emits a finite set of ffi_call signatures and static closure trampolines. Coverage and admission remain incomplete; see the callback section below. |
| glib | `packages/registry/glib/build-glib.sh` | meson bypass | 2.84.4: glib/gmodule/gobject/gio incl. the gdbus client core and the GApplication/GAction/GMenu family (GtkApplication's parent types), hand-curated config.h + glibconfig.h, three patches (no dbus built-ins, wasm callback signatures, wasm credentials backend); GRegex is in, compiled against the pcre2 package — glibmm's `Glib::Error::register_init()` calls `g_regex_error_quark` at startup, so every glibmm consumer needs it |
| pcre2 | `packages/registry/pcre2/build-pcre2.sh` | cmake | 10.44, 8-bit code unit width only, static, no JIT (wasm cannot generate code at runtime), no pcre2grep/pcre2test; backs glib's GRegex. Separate from the `pcre2-source` package, which stages the unbuilt tree MariaDB configures itself |
| expat | `packages/registry/expat/build-expat.sh` | autoconf | dbus config-parser dependency; entropy from kernel getrandom() |
| dbus | `packages/registry/dbus/build-dbus.sh` | autoconf | 1.14.10 (last autotools series): dbus-daemon/dbus-send/dbus-monitor, session bus only, EXTERNAL auth over SO_PEERCRED, package-specific cross-probe cache answers |
| harfbuzz | `packages/registry/harfbuzz/build-harfbuzz.sh` | meson bypass | Single-TU amalgam (src/harfbuzz.cc) with the freetype + glib backends; hand-installed headers and .pc; C++, so harfbuzz.pc carries `-lc++ -lc++abi` from the resolved libcxx (a C consumer's link driver does not add them) |
| fribidi | `packages/registry/fribidi/build-fribidi.sh` | autoconf | pango's bidi dependency, plain cross-compile |
| cairo | `packages/registry/cairo/build-cairo.sh` | meson | 1.18.6 via upstream meson and `sdk/meson/wasm32-kandelo.ini`: image surfaces + ft/fc fonts + png, pdf/ps/svg (GTK3 needs cairo-pdf.h; meson ties them and the script surface to zlib), cairo-gobject; upstream 1.18 already passes typed spline callbacks, so no arity patch; the `LD_PRELOAD`-based cairo-trace tool is not published (Kandelo programs are static) |
| pango | `packages/registry/pango/build-pango.sh` | meson | 1.56.4 via upstream meson and `sdk/meson/wasm32-kandelo.ini` (newest series whose glib/harfbuzz/fontconfig floors the registry meets): pango/pangoft2/pangocairo, no Xft/libthai/introspection; upstream's pango-view/pango-list/pango-segmentation tools are not published from this library package; `src/wasm-callback-arity.patch` wraps 1-argument free/copy functions cast to `GFunc` (`g_list_foreach` / `g_slist_foreach`) or `GCopyFunc` (`g_ptr_array_copy`) (see the arity section below) |
| librsvg | `packages/registry/librsvg/build-librsvg.sh` | meson + cargo-c | 2.63.2, the first package with a Rust core: upstream meson builds the C side and runs `cargo cbuild` for `wasm32-unknown-kandelo-std` against a private Rust sysroot the script assembles in its work root; `libc` is pinned to the Kandelo fork, crates are vendored from the tarball's `Cargo.lock` (checksum-verified), and two crates are patched at the custom-target boundary (`patches/`, see docs/package-management.md "Patches"); pixbuf API on, no pixbuf loader/introspection/avif; the converter is the separate rsvg-convert package |
| rsvg-convert | `packages/registry/rsvg-convert/build-rsvg-convert.sh` | cargo | 2.63.2, librsvg's converter (a Rust program): same source and Rust setup as librsvg (`packages/registry/librsvg/rust-build-env.sh`), built with `cargo build -p rsvg_convert` because upstream's meson rule copies an unsuffixed `rsvg-convert` from the cargo target dir and a Kandelo executable is `rsvg-convert.wasm` |
| Harper | `packages/registry/harper/build-harper.sh` | cargo + cc | 3.0.0: builds `harper-cli.wasm` and `harper-ls.wasm` from the upstream workspace with its fat LTO release profile and complete parser dependencies. `harper-browser-bundle` ships both under `/usr/bin` in one lazy ZIP. Uses the shared private Rust environment and the SDK for native Tree-sitter C sources. Dependency target-recognition patches and one scoped LLVM compiler-pass workaround are documented in `docs/package-management.md` under "Patches". |
| gdk-pixbuf | `packages/registry/gdk-pixbuf/build-gdk-pixbuf.sh` | autoconf | 2.36.12 (last autotools release): png loader compiled in statically, no dynamic loader modules; `gio_can_sniff=no` forces builtin signature sniffing — the default `GDK_PIXBUF_USE_GIO_MIME` path selects loaders via `g_content_type_guess`, which returns `application/octet-stream` without a shared-mime-info database and rejects every image as "Unrecognized image file format" |
| atk | `packages/registry/atk/build-atk.sh` | meson bypass | 2.36.0 (final release; GTK 3.24.34 needs >= 2.32, last autotools 2.28 is too old): hand config.h, glib-mkenums + glib-genmarshal generation, upstream TU list; `src/wasm-callback-arity.patch` adds `gpointer class_data` to 1-argument `class_init` functions and routes atkhyperlink's action interface through `g_wasm_iface_init_thunk` |
| libepoxy | `packages/registry/libepoxy/build-libepoxy.sh` | autoconf | 1.5.4 via autoreconf (tarball ships no configure; xorg-macros from flake.nix): EGL dispatch only, vendored EGL/KHR platform headers + headers-only egl.pc stub; GL symbols resolve by dlopen at first call, so no GL library exists until a context is created |
| gtk3 | `packages/registry/gtk3/build-gtk3.sh` | autoconf | 3.24.34 (last GTK 3): Wayland backend only, no X11/cups/cloudprint; host `glib-compile-resources` via env override (the wasm gio-2.0.pc carries no `glib_compile_resources` variable); libffi/zlib LDFLAGS for the build's own executables (glib's pc files say bare `-lffi`/`-lz`); `src/wasm-callback-arity.patch` fixes arity-changing callback casts (see the arity section below); upstream shared-memory pool allocation |
| basu | `packages/registry/basu/build-basu.sh` | meson bypass | 0.2.1 (standalone sd-bus, extracted from systemd by mako's author): hand config.h, errno gperf tables generated with the wasm cpp, no libcap/audit; built with `-D__linux__` — the kernel emulates the Linux ABI (SO_PEERCRED, SCM_CREDENTIALS) and without it bus-socket.c hits "#error auth not implemented for this OS" |
| mako | `packages/registry/mako/build-mako.sh` | meson bypass | 1.10.0: mako + makoctl on basu's sd-bus; upstream shared-memory pools. The remaining patches rename `parse_boolean` to avoid basu's incompatible static-link symbol and give no-op listeners exact callback types; no icons (add gdk-pixbuf + `HAVE_ICONS` when a demo needs images) |
| libsigcxx | `packages/registry/libsigcxx/build-libsigcxx.sh` | autoconf | 2.10.3 (last release shipping configure): the gtkmm stack's signal library. Package name avoids `+` — the resolver's per-dep env var (`KANDELO_DEP_<NAME>_DIR`) must be a valid shell identifier |
| glibmm / cairomm / pangomm / atkmm / gtkmm3 | `packages/registry/{glibmm,cairomm,pangomm,atkmm,gtkmm3}/build-*.sh` | autoconf | The last autotools release of each `-2.4`/`-1.0`/`-1.4`/`-1.6`/`-3.0` ABI series (2.62.0, 1.12.2, 2.42.0, 2.28.0, 3.24.2); every later point release is meson-only. The recipes still pass `-fwasm-exceptions`, which the SDK now adds to every C++ compile itself. Each builds only its library subdir and installs via the top-level `install-data-am` (umbrella headers + generated config headers + .pc, without recursing into tools/tests/examples). glibmm carries one patch: libc++ dropped the non-standard `char_traits<unsigned char>`, so `contenttype.cc`'s orphaned `basic_string<guchar>` overload is deleted. cairomm/pangomm/gtkmm3 pass the freetype/fontconfig includes explicitly — the host pkg-config does not reliably traverse `cairo.pc`'s `Requires.private` for `--cflags` |
| gtk-layer-shell | `packages/registry/gtk-layer-shell/build-gtk-layer-shell.sh` | meson bypass | 0.9.2: layer-shell for GTK3 windows; wayland-scanner glue for wlr-layer-shell + xdg-shell, version macros passed as `-D` (no version-header template in this release) |
| libxkbregistry | `packages/registry/libxkbregistry/build-libxkbregistry.sh` | meson bypass | The `rxkb_*` half of libxkbcommon 1.7.0 (one TU against libxml2), split into its own package so adding it does not re-key libxkbcommon and cascade a rebuild through gtk3 and every compositor consumer. Waybar's `hyprland/language` module links it |
| fmt / spdlog / jsoncpp | `packages/registry/{fmt,spdlog,jsoncpp}/build-*.sh` | cmake | Waybar's C++ base: fmt 11.2.0, spdlog 1.15.3 (`SPDLOG_FMT_EXTERNAL`), jsoncpp 1.9.6. No toolchain file — each passes `-DCMAKE_SYSTEM_NAME=Linux`, the `wasm32-kandelo-{cc,c++}` wrappers, `-fwasm-exceptions` (now also the SDK's default for C++), and `CMAKE_TRY_COMPILE_TARGET_TYPE=STATIC_LIBRARY` so cmake's compiler probe never links an executable. fmt carries one patch: `format.h` calls `malloc`/`free` without including `<cstdlib>`, which glibc provides transitively and libc++-on-musl does not |
| waybar | `packages/registry/waybar/build-waybar.sh` | meson bypass | 0.14.0, the O2 gate's bar: core + the dependency-free compositor module families (hyprland, sway, river, dwl, niri, wayfire, wlr-taskbar) + `simpleclock`. The `is_linux` modules (battery, cpu, memory, systemd units) stay out — their headers are guarded on `__linux__`, which wasm32-unknown-unknown does not define, and nothing here serves `/proc`, `/sys` or logind. `src/glib-static-init.c` forces glib's initializer ahead of gobject's with a priority-101 constructor: upstream relies on shared-library load order for that, which a static link does not have |
| FFmpeg | `packages/registry/ffmpeg/build-ffmpeg.sh` | custom configure | n9.0, unpatched: `--arch=wasm --target-os=none` (upstream knows wasm and its simd128 extension; `--target-os=none` makes configure probe everything instead of assuming the build machine's OS). Never `--disable-asm`, which also turns off simd128. `--disable-autodetect` keeps the dependency set equal to `depends_on`, and then needs `--enable-pthreads`, since threads are autodetected. The configure arguments compiled into the binaries name dependency prefixes symbolically (`ffmpeg_normalize_configuration`), so the build is the same on every computer. ffplay draws through SDL2's GLES2 renderer on `kandelo-gl`, so it needs a kgpu display computer (the ffplay and FFmpeg video computers); on any other computer `eglInitialize` fails with one `kandelo-gl:` diagnostic |

## Callback signatures across GLib and GTK dispatch

Wasm checks the function type of every `call_indirect`. Calling through
a cast with incompatible arguments or return type is undefined behavior
in C. Some native calling conventions tolerate particular mismatches;
that does not make the call portable. On Wasm, a mismatch in the lowered
function signature traps with `null function or function signature
mismatch`. Casting a pointer does not adapt the function it points to.

One mismatch needs no patch. A call through a pointer declared with empty
parentheses, such as bash's `Function *`, may pass more arguments than the
function takes: the SDK drops the extra ones. Don't add wrappers for it, and
don't cast such a call to a prototyped type, which turns the rule off. See
[`unprototyped-call`](sdk-workarounds.md#unprototyped-call), one of the
[SDK workarounds](sdk-workarounds.md).
The casts below name a prototype, so they still need adapting, either with
the patches described here or by compiling the C project that makes the calls
with `-fkandelo-drop-extra-arguments`
([`extra-arguments`](sdk-workarounds.md#extra-arguments)). Kandelo's own GLib
and GTK packages predate the flag and carry patches.

GLib and GTK contain callback casts that need explicit adaptation for
this target. The port carries
`packages/registry/glib/src/wasm-callback-signatures.patch`, which
repairs the following dispatch paths. This list is not evidence that
every callback boundary in the dependency stack is correct:

- `g_list_free_full` / `g_slist_free_full` / `g_queue_free_full` call
  the `GDestroyNotify` (1 argument) through `GFunc` (2 arguments).
- `g_list_sort` / `g_slist_sort` / `g_array_sort` / `g_tree_new` store
  a `GCompareFunc` (2 arguments) and invoke it as `GCompareDataFunc`
  (3 arguments).
- The `G_DEFINE_TYPE` / `G_DEFINE_INTERFACE` /
  `G_DEFINE_DYNAMIC_TYPE_EXTENDED` macros in `gtype.h` /
  `gtypemodule.h` register 1-argument `class_init` / `instance_init` /
  `iface_init` functions through 2-argument `GTypeInfo` slots. The
  patched macros generate matching `*_intern_*` wrappers, so code that
  uses the macros (all of gio, GTK later) is fixed at compile time.
- `G_IMPLEMENT_INTERFACE` and `G_IMPLEMENT_INTERFACE_DYNAMIC` retain
  their public `GInterfaceInitFunc` contract: two pointer arguments,
  with NULL interface data. Typed two-argument callbacks keep that
  arity, including callbacks whose first pointer names an interface
  structure. Conventional one-argument callbacks explicitly use
  Kandelo's `G_IMPLEMENT_INTERFACE_UNARY` or
  `G_IMPLEMENT_INTERFACE_DYNAMIC_UNARY` adapter. Those macros route
  through `g_wasm_iface_init_thunk`, carrying the unary function in
  `GInterfaceInfo.interface_data`. NULL callbacks are valid in both
  forms. Do not infer arity with `_Generic` against only the exact
  typedef: a typed two-argument callback has a distinct C function
  type and would be misclassified as unary. The GLib/GIO, GTK, ATK,
  Pango and GdkPixbuf patches migrate their actual unary registrations
  to the explicit adapter; GLibmm's upstream interface test does too.
  A new consumer must choose its real signature. The focused control
  in `packages/registry/glib/tests/check-interface-init-contract.sh`
  exercises the actual patched macros and thunk in separate Wasm
  translation units; it supplements normal rebuilt consumer tests.
- `g_object_add_weak_pointer` / `g_object_remove_weak_pointer` cast
  the 1-argument `g_nullify_pointer` to `GWeakNotify` (2 arguments) —
  routed through a matching 2-argument wrapper. Every
  `GtkEventController` registers a weak pointer on its widget, so any
  widget with a gesture trapped on dispose.
- Class and interface vtable handlers: for an n-parameter signal the
  per-type marshal calls `callback (instance, p1..pn, user_data)`, but
  a class closure's callback is the vtable slot,
  `handler (instance, p1..pn)` — one argument short on every
  class-closure emission (GTK's `display::opened`, `widget::destroy`,
  every default handler). The patched
  `g_type_class_meta_marshal{,v}` / `g_type_iface_meta_marshal{,v}` in
  `gobject/gclosure.c` skip the per-type marshal and invoke the vtable
  slot through libffi at exact arity
  (`g_wasm_vtable_meta_marshal{,_va}`, modeled on
  `g_cclosure_marshal_generic` minus the trailing data argument).
  Still unpatched by design: user handlers connected with fewer
  arguments than the signal (`g_signal_connect (win, "destroy",
  G_CALLBACK (gtk_main_quit), NULL)`) ride the per-type c-closure
  marshal and still trap — connect with a wrapper of exact arity.
- GTest: `g_test_add_func` / `g_test_add_data_func{,_full}` store the
  0- or 1-argument test function (and the `GDestroyNotify`) cast to
  the 2-argument `GTestFixtureFunc` and call it through that type, so
  every GTest case trapped before it ran. The patched `gtestutils.c`
  keeps the typed callbacks on the test case and calls each through
  its own type, with upstream's teardown/free ordering unchanged.
- Source closure lifetime callbacks use matching `void(gpointer)`
  adapters. `g_closure_ref` returns a pointer, so it cannot be invoked
  directly through the source table's void-returning callback type.
- Native child-watch dispatch uses the public void
  `GChildWatchFunc(GPid, gint, gpointer)` callback. An explicit adapter
  discards the separate inner GClosure boolean result, retaining its
  existing Unix ULONG PID representation. Do not change one boundary's
  return or argument types to resemble the other.
- Generic signal return conversion reads `G_TYPE_INT64` and
  `G_TYPE_UINT64` at their full width. `ffi_arg` is only 32 bits on
  wasm32; reading a 64-bit result through it discards the upper bits.

GTK 3 carries the same idiom in its own code. The port's
`packages/registry/gtk3/src/wasm-callback-arity.patch` fixes the
following seven shapes. Other registrations and virtual methods still
need their own contract checks:

- Handlers connected with fewer arguments than the signal
  (`default_display_notify_cb`, `display_opened_cb`,
  `display_closed_cb`) get the full marshal arity.
- Hand-written `get_type` functions that cast a 1-argument
  `class_init` to `GClassInitFunc` (2 arguments) or a 1-argument
  instance init to `GInstanceInitFunc` (2 arguments) — the
  `G_DEFINE_TYPE` macro thunks from the glib patch do not cover
  `g_type_register_static` call sites (GtkWidget, GtkContainer,
  GtkCellRenderer, GtkToolButton, GtkStyleProvider,
  GtkFileChooserEmbed).
- Hand-written `GInterfaceInfo` literals that cast a 1-argument
  interface init to `GInterfaceInitFunc` — rerouted through glib's
  `g_wasm_iface_init_thunk` with the init function in
  `interface_data`.
- `g_signal_connect_swapped` of a 1-argument function to a signal
  whose swapped closure calls at 2 arguments
  (`_gtk_style_provider_private_changed` in `gtkstylecascade.c`) —
  replaced by a 2-argument wrapper at connect and disconnect.
- `(GtkCallback)` casts of 1-argument functions
  (`gtk_widget_destroy`, `gtk_widget_show_all`, and static helpers)
  passed to `gtk_container_foreach` / `forall`, which call at
  2 arguments — each cast site gets a `*_wasm_cb` wrapper of exact
  arity.
- `(GWeakNotify)` casts of 1-argument functions
  (`gail_focus_object_destroyed` in `gtk/a11y/gtkaccessibility.c`) —
  the function gains the `GObject *where_the_object_was` argument.
  The atk patch fixes the same shape in `atkgobjectaccessible.c`.
- Function-pointer registration casts: `gtk_main_do_event` (1
  argument) cast to `GdkEventFunc` (2 arguments) at
  `gdk_event_handler_set` in `gtkmain.c` — every event dispatch goes
  through `_gdk_event_emit`, so this traps on the first event.
  Replaced by a 2-argument `gtk_main_do_event_wasm_cb` wrapper.

The separate `wasm-application-default-vfuncs.patch` supplies correctly
typed defaults for all fourteen `GtkApplicationImplClass` virtual
methods. It preserves the original no-op, zero and false behavior;
parent chaining still invokes the actual declared method signature.

Audit each registration together with its eventual invocation. Record
the callback's real type, the dispatcher's argument and return types,
and any metadata that controls signal or libffi marshalling. An erased
storage type such as `GCallback` does not by itself prove a defect;
the eventual call must match the function. Conversely, a cast can hide
a mismatched default virtual method even without a registration macro.
Use explicitly typed adapters where signatures differ, preserving the
public callback contract, return value and callback lifetime. Do not
replace a public binary callback contract with a universal unary thunk.

Validate shared dispatch with separate translation units and actual
library execution. Cover static and dynamic type/interface construction,
normal and swapped signal handlers, class and interface virtual methods,
GValue and variadic marshalling, and source/weak/destroy callbacks. Check
return values as well as argument counts, including 64-bit integers on
wasm32. Existing focused checks cover only their named paths; upstream
GObject tests and rebuilt consumers remain necessary. A successful demo
startup does not establish callback completeness.

The in-tree libffi implementation is also a compatibility surface to
validate, not a complete replacement established by its exported symbols.
Its generated calls cover up to eight arguments with at most two non-i32
arguments, plus all-i32 calls through twenty-two arguments. Closure
families and their slot pools have separate bounds. Currently some
signatures pass `ffi_prep_cif` but abort when `ffi_call` finds no generated
dispatcher. ABI validation and true variadic calls have additional gaps.
These are ordinary implementation gaps. Required GLib signatures need
actual support; signatures outside the supported contract need correct
preparation failure. Do not extend one observed signature and infer full
coverage, or describe these limits as unavoidable Wasm boundaries.

The `gobject-callback-tests` package and
`host/test/gobject-callback-contract.test.ts` provide a durable CPU gate:
separate-unit argument/return/source cases, binding/class-handler/child-watch
lifecycle cases, and ten pinned upstream GObject targets. Build through the
normal resolver using the commands in
`packages/registry/gobject-callback-tests/README.md` before running the
host test in the declared dev shell. Missing artifacts fail.
The normal SourceOnly run at source `540b2fd5e2` passes all 75 focused
callback/binding/class-handler cases and four upstream targets. Six upstream
targets still fail; the child-watch and upstream callback adaptations have
not yet run in the normal guest, so the combined gate remains red. Upstream
generic-marshaller and all-types cases already reproduce accepted
signatures that abort in the current libffi dispatcher. Keep those
failures and original assertions visible until their contracts work.

For a new trap, map the exact loaded binary and its inputs before
attributing a cause. Compare headers, static libraries and side modules
with the normal resolver's selected dependency closure to distinguish a
stale build from a callback type defect. Keep diagnostic binaries separate
from normal product artifacts. Current executable links reject missing
symbols outside the declared host import list. Shared-library side modules
resolve imports dynamically, so inspect their unresolved symbols with
`wasm32-kandelo-nm` when a port traps before `main`.
Also inspect function signatures and dynamic-linking diagnostics rather
than assuming the executable linker silently accepted a missing function.

CPython's source recipe takes its source, work directory, output directory,
sysroot, zlib prefix, and guest prefix from the package-resolver contract. It
builds native generators and the target runtime only under the caller-owned
work root, layers CPython-specific cross probes on `sdk/config.site`, and emits
`python.wasm` plus the declared non-Wasm `python-runtime.zip`. The
disabled legacy `python-vfs` compatibility recipe consumes those two artifacts
from one resolver dependency root; it does not read CPython's source or build
directories. Staging does not publish that image.

## SQLite Official Project Tests

SQLite's upstream `test/testrunner.tcl` permutations can be run through
Kandelo with `scripts/run-sqlite-project-unit-tests.sh`. The wrapper runs the
existing official test runner on the Node host, the browser host, or both, and
writes per-host artifacts plus `combined-summary.md` under the ignored
`test-runs/` directory. Copy selected evidence to retained storage when needed;
do not commit raw runner databases or logs.

Build the Tcl and SQLite testfixture prerequisites first:

```bash
bash packages/registry/tcl/build-tcl.sh
bash packages/registry/sqlite/build-testfixture.sh
```

Kandelo builds both the shipped SQLite library and the official testfixture
with compound-select, expression, JSON, and trigger recursion limits that fit
current browser and Node WebAssembly host stacks. The testfixture patch set
reads those compiled limits and omits only upstream stress cases that
deliberately exceed them; it does not turn platform failures into successful
SQLite results. The `sqllimits1.test` SQL-length filler stays comment-only so
the length-limit check does not hit the lower expression-depth limit first.

Then run the harness:

```bash
scripts/run-sqlite-project-unit-tests.sh --host both --permutation full
```

Use `--explain` to ask SQLite's testrunner to print the planned jobs without
starting a full permutation run. Browser runs launch the SQLite-only demo page
through Vite with `KANDELO_BROWSER_DEMO_INPUTS=sqlite-test` and disable HMR
with `KANDELO_BROWSER_TEST_NO_HMR=1` so long test runs do not churn on
artifact writes.

## Troubleshooting

**"sysroot not found"**: Run `./run.sh setup`, which builds the musl
sysroot from scratch when it is missing. If the sysroot already exists
but you just edited `libc/musl-overlay/` or `libc/glue/`, `setup` only
re-syncs headers — rebuild it explicitly with `bash
scripts/build-musl.sh`.

**Graphics shim libraries missing**: Programs using DRM/KMS/GBM/EGL/GLES link
against sysroot libraries built by `scripts/build-musl.sh`. Rebuild the sysroot
with `scripts/dev-shell.sh bash scripts/build-musl.sh`, then use
`wasm32-kandelo-pkg-config --cflags --libs libdrm gbm egl glesv2` from the package
build script. Do not vendor these libraries into the package archive; package
the resulting program or VFS image instead.

**"kandelo-kernel.wasm not found"**: Run `./run.sh setup` first.

**Fork fails or the host rejects `asyncify_*` exports**: Rebuild the program
through `scripts/run-wasm-fork-instrument.sh`. Fork-using programs must export
the complete `kandelo_fork_*` set. Legacy Asyncify artifacts are intentionally not
accepted. See [fork-instrumentation.md](fork-instrumentation.md).

**"Maximum call stack size exceeded" in browser**: Identify the trapped
functions first. Deep guest recursion can exhaust the engine's native
Wasm call stack independently of fork instrumentation or the linear-memory
shadow stack. If the trace points to fork continuation code, inspect the
fork-path closure with `wasm-fork-instrument --discover-only` and check
whether `call_indirect` broadens it. Literal table indexes are checked
against active element slots, but dynamic indexes, passive `table.init`,
and dynamic table writes remain conservative. See the large-compiler
diagnostics below for other resource boundaries.

**Deterministic heap corruption / `memory access out of bounds` in malloc**:
Check the linked shadow-stack size before suspecting the allocator. A
frame larger than the remaining stack can silently overwrite globals.
The SDK defaults to 8 MiB only when no stack size was requested; explicit
requests are honored, and repeated requests use the last linker operand.
A script invoking Clang directly must choose its own stack size or get
wasm-ld's roughly 64 KiB default. `wasm-objdump -x prog.wasm` shows
`__stack_pointer`; subtract the linked stack size to find its bottom.
See [SDK stack policy](sdk-guide.md#why-an-8-mib-main-thread-stack).

**Process hangs on read**: The fd might be in blocking mode waiting for data. Check that writers are properly closing their end of the pipe.

**Browser SharedArrayBuffer unavailable**: Ensure COOP/COEP headers are set. In production, the service worker handles this. In dev, Vite's config sets them.

### Large compiler builds and runtime limits

Large toolchains can fail at several independent layers. Capture the
first diagnostic and a symbolized trace before changing resource limits.

- **Native LLVM linker crash with very large custom sections:** Inspect
  object and archive section sizes, including compiler-facts metadata,
  rather than only code size. LLVM toolchain builds have produced several
  GiB of facts, exceeding native linker's signed section-offset capacity.
  Preserve the facts required for fork analysis; do not remove metadata
  or skip instrumentation/admission to make the link finish. Consult
  [compiler-facts format](fork-instrumentation.md) and the [SDK guide](sdk-guide.md)
  for the supported representation.
- **Native Binaryen crash during optimization:** A trace in recursive
  `StackIRGenerator` on a small macOS worker stack indicates a host-tool
  stack boundary. For that diagnosed case, `BINARYEN_CORES=1` runs the
  normal optimization on the main thread. Keep the full optimization and
  admission path; this is not a default requirement for all packages.
- **Browser executable-memory allocation failure:** Record the engine
  diagnostic and compare a fresh computer with repeated tool invocations.
  Compiled code consumes an engine-managed arena separate from guest
  linear memory. See the documented
  [Firefox executable-code limit](browser-support.md#firefox-executable-code-limit).
- **Browser native call-stack exhaustion:** Deep compiler recursion can
  hit an engine's call-stack limit even when the guest shadow stack has
  room. A larger `-z stack-size` or memory maximum does not fix it. Compare
  engines and preserve the real failing trace as a documented boundary.

Report successful compiler cases separately from diagnosed engine
failures. A test that asserts the boundary proves the diagnostic, not
successful compilation of the failed case.
