# Kandelo CI base image

The Kandelo CI base image is a Linux container image that GitHub's runner
can use as a job container and that presents as a Kandelo computer. A step
that runs `bash`, `sh`, `git` or any other program on `PATH` runs that
program in one Kandelo computer held by the container. JavaScript actions
run natively with the runner's own Node. Homebrew is not in this image:
`kandelo-dev/brew`'s Dockerfile installs it `FROM` this image. The design
and its reasons are in
[the CI container design](plans/2026-12-10-kandelo-ci-container-design.md).

## Build it

```bash
images/ci-base/build-ci-base-image.sh                          # this machine's platform
images/ci-base/build-ci-base-image.sh --platform linux/amd64   # GitHub's runners
```

The script builds the partial shell with `./run.sh partial shell ...`,
composes the guest root over it with the Rust image builder, and runs
`docker buildx build` with the prepared guest as the `guest` build
context. Composing lays `images/ci-base/ci-base.kandelo-manifest` over the
partial shell with `xtask vfs-image build --base ... --materialize-lazy
local-binaries/source-only-v1`. That flag makes every lazy file the shell
inherits resident in its own inode, keeping its owner, mode and links,
with bytes read from the partial build's program view; runtime-core
checks each file's and archive's SHA-256 as it does for a guest's lazy
read, and the build fails if a resource is missing, differs, or declares
no digest, or if anything is still lazy. `xtask vfs-image
check-ci-base-guest` then checks the result and writes
`guest-programs.txt`, every executable file, or symlink to one, in `/bin`,
`/sbin`, `/usr/bin` and `/usr/sbin`, where the Dockerfile links the shim.
The kernel is `xtask build-deps resolve kernel`'s. No guest boots while the
image is built. The image is loaded into the local Docker daemon as
`kandelo-ci-base:local` (`--tag` names another). The guest is the same
for every platform, so `--guest local-binaries/ci-base/guest` reuses one
already prepared. The script pushes nothing.

The guest has the shell's base programs, the developer SDK, git, curl,
Ruby, Perl, tar and its compressors, and the autotools, pkgconf
and texinfo. Every file is in the image: nothing is fetched lazily when a
job first runs a program.

The manifest also declares what the container and Homebrew rely on, each
with its reason beside it: `/etc/homebrew/brew.env` (from
`images/ci-base/brew.env`), a requirement that the base carry
`/usr/lib/ruby/4.0.0/bootsnap.rb`, an empty `/.dockerenv`, and the
`/usr/local` directories owned by the guest user. `check-ci-base-guest`
refuses an image with a lazy file, an `/etc/os-release` without
`ID=kandelo`, a `/bin/sh` that is not dash, or anything under `/usr/local`
that is not a directory owned by 1000:1000, so a directory the shell adds
there must be declared in the manifest.

`/bin/sh` is dash, as on GitHub's Ubuntu runners, where Homebrew's Linux
CI runs; Kandelo's other images keep bash. Configure scripts and make
recipes run `/bin/sh`, and Kandelo's dash starts a simple command with
`posix_spawn`, one process start where bash's fork and exec cost two. In
one local ncurses build this cut configure from 200 to 159 seconds and
the whole build from 611 to 538. The canonical shell doesn't carry dash,
so the image declares it itself: `images/ci-base/ci-base.kandelo-manifest`
places `/usr/bin/dash` and the `/bin/sh` link, and the build script lays
that manifest over the partial shell with `xtask vfs-image build --base`.

## What is in the image

| Path | What it is |
|---|---|
| `/bin`, `/sbin`, `/usr/bin`, `/usr/sbin` | One link to the shim per guest program. `/usr/bin/tail` is Debian's, for the runner's `tail -f /dev/null` |
| `/usr/local` | Shared: the container's own directory, created from the guest image's and owned by 1000:1000. Homebrew's prefix |
| `/opt/kandelo/bin` | The shim, the daemon, `kandelo-cc` and the native Node |
| `/opt/kandelo/lib` | The compiler plugin and jemalloc, the daemon's allocator |
| `/etc/opt/kandelo/guest-daemon.json` | Daemon configuration for the guest image, user, shared paths and delegation |
| `/opt/kandelo/guest` | The prepared guest image and kernel |
| `/nix/store` | The native closure: Node 24, jemalloc, LLVM 23.1.3 with Kandelo's lld, Binaryen |
| `/run/kandelo` | The daemon's socket, lock and log (`guest.sock.log`) |

The guest has `/.dockerenv`, `/etc/os-release` with `ID=kandelo`, and
`/etc/homebrew/brew.env`:

```sh
HOMEBREW_NO_INSTALL_FROM_API=1
HOMEBREW_BREW_GIT_REMOTE=https://github.com/kandelo-dev/brew
HOMEBREW_CORE_GIT_REMOTE=https://github.com/kandelo-dev/homebrew-core
HOMEBREW_TEST_TIMEOUT_SECS=1800
HOMEBREW_BOOTSNAP_GEM_PATH=/usr/lib/ruby/4.0.0/bootsnap
HOMEBREW_NO_VERIFY_ATTESTATIONS=1
```

`HOMEBREW_TEST_TIMEOUT_SECS` comes from one measurement: ncurses' `brew
test` took 11m24s in the guest and 1m03s natively on the same machine.
1800 s leaves 2.6 times that. Upstream calls the variable private API, so
an image that installs Homebrew checks that `test.rb` still reads it.
Lower it as Kandelo gets faster.

`HOMEBREW_BOOTSNAP_GEM_PATH` turns on Homebrew's bootsnap, which keeps
Homebrew's Ruby files compiled and its load path listed between `brew`
commands. Homebrew sets it only for its Portable Ruby; Kandelo's Ruby ships
bootsnap the same way (`packages/registry/ruby/README.md`), so the image
names it, and checks that the file is there.

`HOMEBREW_NO_VERIFY_ATTESTATIONS` is temporary and must be revisited.
`brew test-bot` turns attestation checks on for homebrew/core, and those
need a `gh` formula and bottles attested by Homebrew; Kandelo has neither.
See "Verify Kandelo bottles' build attestations" in
[Future improvements](future-improvements.md).

## How a program runs

The first shim starts the daemon (`/opt/kandelo/bin/kandelo-guest-daemon`)
under a lock and connects to its socket; later shims connect to the same
daemon. The daemon boots one Kandelo computer and runs every program in it
as uid 1000 (`maker`, home `/home/maker`) with `maker`'s groups, whatever
the native user is.
The shim relays its arguments, environment, working directory, terminal
size, stdin and signals, writes the program's stdout and stderr, and
exits with the program's status. A program killed by a signal the shim
relayed kills the shim with the same signal.

The guest sees these native paths at the same path when they exist:
`/__w`, `/__e` (read-only), `/__t`, `/github`, `/tmp`, `/var/tmp` and
`/usr/local`. The container's `/tmp` takes the place of the kernel's tmpfs
there (see "Building in /tmp" in the [SDK guide](sdk-guide.md#building-in-tmp)).
Everything else in the guest root is the guest image, read from its file
as the guest needs it. What the guest writes there is held in memory and
is lost when the daemon stops. That includes `/run`, which the kernel's
own tmpfs serves in every Kandelo computer.

`cc`, `clang` and the other SDK driver programs are delegated to the
native `kandelo-cc` when every path they use is on a shared path, as they
are under `/__w`, `/tmp`, `/var/tmp` and `/usr/local`. Homebrew installs
into `/usr/local` and builds in `HOMEBREW_TEMP`, which is `/var/tmp` when
the user can write it and `/tmp` otherwise, so both are shared. Elsewhere,
such as in `/home/maker`, they run in the guest, which is much slower. The
daemon's log records each decision.

`kandelo-rustc-wrapper` is delegated too, to `/opt/kandelo/rust/bin/rustc`, and
`kandelo-go-tool` to the tools in `/opt/kandelo/go/pkg/tool/linux_amd64`.
This image includes neither; an image built on it that installs a guest Rust or
Go can add the matching native one there. Without it, the compiler runs in the
guest. See [Running rustc natively](sdk-guide.md#running-rustc-natively) and
[Running Go's tools natively](sdk-guide.md#running-gos-tools-natively).

Each guest process and thread runs in its own Node Worker, so a script
that starts thousands of programs starts thousands of Workers. The daemon
gives each one's heap room to start in (`--min-semi-space-size=16`) and has
V8 not mark it early (`--no-incremental-marking`), so most Workers end
before they collect garbage that is discarded with them.

The shim starts the daemon with jemalloc instead of glibc's allocator,
which kept gigabytes that finished processes had freed; `ALLOCATOR` in
`crates/kandelo-guest-shim/src/main.rs` says why. Only the daemon uses it.

## Use it in a Dockerfile

A Dockerfile `FROM` this image, such as `kandelo-dev/brew`'s, works under
these rules:

- Each shell-form `RUN` starts `/bin/sh`, a shim, so it runs in the guest
  as uid 1000 and boots a daemon for that step (a few seconds). Only
  `/usr/local`, `/tmp` and `/var/tmp` reach the next layer. Install into
  `/usr/local`, and remove what a step leaves in `/tmp` and `/var/tmp`.
  Files in `/usr/local` keep the permissions the guest gave them; elsewhere a
  guest `chmod` lasts only until the daemon exits, and the files it
  created are owner-only in the next layer.
- Do not set `USER`. The native user must stay root: the runner's `docker
  exec` runs as the image's user, and the shim and daemon need
  `/run/kandelo` and the runner's mounts. The guest user is 1000 anyway.
- A `WORKDIR` must exist in the guest too, such as `/usr/local/...` or
  `/home/maker`.
- `COPY` and `ADD` are native and write the image's own files, so they
  reach the guest only under `/usr/local`. Use `--chown=1000:1000`.
- A `RUN --mount=type=cache` reaches the guest only under `/usr/local`;
  point caches such as `XDG_CACHE_HOME` there.
- Do not replace `/bin`, `/usr/bin` or the other shim directories, and do
  not install native packages: there is no native package manager, and
  `apt-get` is not there.
- `ENV HOME=/home/maker` and `ENV PATH=/usr/local/sbin:/usr/local/bin:...`
  are set; `/usr/local/bin` comes first, as Homebrew expects.

## Boundaries

- A native program cannot run a guest program except through a shim. A
  WebAssembly program in `/usr/local/bin` or `/__w` run by a native
  process, such as a JavaScript action, fails. Scripts there work when
  their interpreter is a shim (`#!/bin/bash`, `#!/usr/bin/env ruby`).
- A guest program that exits with status 128+n is reported as death by
  signal n only when the shim relayed signal n to it.
- The shim reads stdin as it arrives, whether or not the program reads it.
- Guest programs append to files on the shared paths (`>> $GITHUB_ENV`,
  logs, git's reflogs) because the daemon declares itself their only
  appender. A native process must not write a file while a guest program
  appends to it; the runner writes between steps.
- Docker Desktop shares host directories over virtiofs, where Landlock
  denies the delegated tool its files, so a compile under a bind-mounted
  `/__w` fails there. A Linux runner's bind mounts are local directories.
- The runner's `--network` and its Docker socket mount are not used by the
  guest; the guest reaches the network through the daemon, which turns on
  the Node host's outside TCP, and its UDP too (`udpNetwork` in
  `guest-daemon.json`), as curl's formula test makes an HTTP/3 request.

## Test it

```bash
images/ci-base/runner-replay-test.sh [--homebrew]
```

replays what the runner does with a job container: `docker create
--entrypoint tail` with the runner's mounts and its real Node 24
externals, the OS check, step scripts run with `docker exec -i ... bash
-e`, `cc` delegated in `/usr/local`, `/tmp` and `/var/tmp` and under
`/__w` and run in the guest in `/home/maker`, the runner's Node run natively, and `tar`
of a `/usr/local` path. `--homebrew` then installs Homebrew into `/usr/local`
as `install.sh` does. The shim's tests (`cargo test -p
kandelo-guest-shim`) and the daemon's (`host/test/guest-exec-daemon.test.ts`)
cover the protocol against fakes.
