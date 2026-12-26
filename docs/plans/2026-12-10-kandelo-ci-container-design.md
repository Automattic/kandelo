# Kandelo CI container: design

Date: 2026-12-10
Status: the base image is implemented; see
[the CI base image](../ci-base-image.md) for how it is built and used. The
fork's `Dockerfile` and `kandelo-docker.yml` are in kandelo-dev/brew and are
being proven in GitHub CI. This is a design, not evidence of validated
behavior.

## Why

Kandelo publishes Homebrew bottles from `kandelo-dev/homebrew-core`, a tap
made by `brew tap-new` with the `kandelo-dev/brew` fork. Upstream Homebrew
builds Linux bottles with its own workflows (`tests.yml`, `publish.yml`,
`brew test-bot`, `brew pr-pull`) in a GitHub Actions *container job*:

```yaml
runs-on: ubuntu-latest
container:
  image: ghcr.io/homebrew/brew:main
```

The workflows then run as they would on any Homebrew machine. Kandelo wants
the same: the tap keeps upstream's generated workflows, and only the image
name changes. For that, a Linux container has to *present as a Kandelo
machine*. Every program the job runs (`bash`, `brew`, `git`, `tar`, `cc`)
runs in a Kandelo guest, while GitHub's runner keeps working as it does with
any container.

A local proof is done. In a Kandelo guest on the Node host, ncurses 6.6 from
the tap built from source, `brew bottle` bottled it, the bottle installed,
and upstream's `brew test` passed. The rest of this document describes how
to package that guest as a container that GitHub's runner can drive.

## Goal

- An image, `ghcr.io/kandelo-dev/brew`, that GitHub's runner can use as
  `container.image` for a Linux job, built on a Kandelo base image from
  Automattic/kandelo.
- Inside it, upstream's `Homebrew/actions/setup-homebrew`, `brew test-bot`
  and `brew pr-pull` run unchanged, as they would on a Kandelo machine with
  Homebrew installed.
- Compiles and links leave the guest through SDK tool delegation
  (`docs/sdk-guide.md`, "Running SDK tools natively"), so builds take
  minutes, not hours.

Non-goals:

- Running the GitHub runner itself in Kandelo. The runner and its Node run
  outside the guest, in the container.
- A general-purpose "Kandelo as Docker" product. This image serves CI.
- macOS bottles, or any `runs-on: macos-*` row. The tap's matrix has one
  Linux row.

## How the runner drives a container

These are facts from `actions/runner` (`ContainerOperationProvider.cs`,
`DockerCommandManager.cs`, `StepHost.cs`) and `setup-homebrew`, and they set
the design's constraints.

1. The runner creates the container with its own entrypoint:
   `docker create --entrypoint tail <image> -f /dev/null`. The image's
   `ENTRYPOINT` and `CMD` never run.
2. It bind-mounts its directories at fixed paths: the work tree at `/__w`,
   its externals at `/__e` (read-only), tools at `/__t`, `$HOME` at
   `/github/home` and the workflow directory at `/github/workflow`. Temp
   files go in `/__w/_temp`.
3. It reads the image's `PATH` with `docker inspect` and passes it to every
   step.
4. It checks the OS with `docker exec <cid> sh -c "cat /etc/*release | grep
   ^ID"`. If the ID is `alpine`, it uses its Alpine Node build.
5. Each `run:` step is `docker exec -i --workdir W -e NAME... -e PATH=...
   <cid> bash -e /__w/_temp/<uuid>.sh` (with the step's `shell`).
6. JavaScript actions (`actions/checkout`, `actions/cache`, `setup-homebrew`'s
   `main.mts`) run as `/__e/node24/bin/node` inside the container. That Node
   is a glibc build; the container must be able to run it natively.
7. `setup-homebrew` runs `/bin/bash main.sh`. `main.sh` finds `brew` on
   `PATH`, treats the machine as a container if `/.dockerenv` exists, and
   returns `gems-path` under `$HOMEBREW_REPOSITORY` for `actions/cache`,
   which saves and restores it with the container's `tar`.

So the container has two kinds of programs: those the runner starts by path
for itself (`tail`, `/__e/node24/bin/node`), which must run natively, and
everything found through `PATH` or by absolute system path (`sh`, `bash`,
`git`, `tar`, `brew`), which must run in the guest.

## Design

### Two worlds in one container

- **Native world.** The base is a glibc Linux image (Debian slim), so the
  runner's Node and `tail` run. Kandelo's native pieces live outside every
  `PATH` directory: Node and the Kandelo host, plus the native SDK
  (`kandelo-cc`, LLVM 23.1.3 and its plugin) used for delegation. They come
  from a Nix closure under `/nix/store`, so they need nothing from `/usr`.
- **Guest world.** Every executable in `/bin`, `/sbin`, `/usr/bin`,
  `/usr/sbin`, `/usr/local/bin` and `/usr/local/sbin` is replaced by one
  native *shim*. A shim forwards its argv, environment, working directory
  and standard streams to a long-lived *daemon* that holds a
  `NodeKernelHost`, and the daemon runs the guest program of the same path.
  The shim exits with the guest program's status.

The runner sees an ordinary Linux container; every program it asks for by
name is Kandelo's.

### Same path on both sides

A path the runner and the guest both touch must name the same bytes in both
worlds. The daemon mounts these container directories into the guest at the
same path, with `extraMounts`:

| Path | Why |
|---|---|
| `/__w` | Work tree, checkout, step scripts in `/__w/_temp` |
| `/__e` (read-only) | Runner externals; harmless to share |
| `/__t` | Tool cache |
| `/github` | `$HOME` and the workflow event files |
| `/tmp` | Scratch shared by native actions and guest steps |
| `/usr/local` | The Homebrew prefix. `actions/cache` saves `gems-path` from it natively, and guest `brew` writes it |

`/usr/local` uses `seedFromImage` (Automattic/kandelo#1966): at image build
time the daemon copies the guest image's `/usr/local` into the container's
`/usr/local` once, and from then on the guest reads and writes the container
directory. That puts Homebrew's repository, Cellar and taps in the image
layer, where native `tar` and `docker commit` see them.

Everything else in the guest root (`/etc`, `/var`, `/home`) is the guest's
own and lives for the life of the daemon, which is the job.

Delegation requires the build directory to be on a host mount. Homebrew
builds in `HOMEBREW_TEMP` (`/tmp`) and installs into `/usr/local`, both
shared, so compiles and links there can be delegated.

### The shim

A Rust binary (a new crate under `crates/`), statically linked against
musl so it runs before any library path is set up.

- Resolves its own `argv[0]` against `PATH` as the kernel would, so
  `/usr/bin/env` and `bash` from `PATH` both name the guest path.
- Connects to the daemon's Unix socket. If no daemon answers, it starts
  one under an `flock`, detached with `setsid`, and waits for the socket.
  The first `docker exec` of a job therefore boots the guest, and later
  steps reuse it.
- Sends `START` with argv, guest path, environment, working directory and
  whether stdin is a terminal (with its size). Then it relays: its stdin as
  `STDIN` frames, end of input as `STDIN_EOF`, signals it receives as
  `SIGNAL`, terminal resizes as `RESIZE`. It writes `STDOUT` and `STDERR`
  frames to its own descriptors and exits with `EXIT`'s status, raising
  the same signal on itself for a signal death.

### The daemon

The daemon is TypeScript in `host/`. *Why not Rust:* it is a thin service
over `NodeKernelHost`, which exists only as a TypeScript API in the Node
process; a Rust daemon would still have to run that Node process and talk
to it. The code carries a `WHY` comment saying so.

- Boots one `NodeKernelHost` from the prepared guest image with the mounts
  above and `sdkToolDelegation` on (`SDK_DRIVER_PROGRAMS`, the Nix
  `kandelo-cc`).
- For each `START`, calls `spawnFromVfs(path, argv, { env, cwd, uid, gid,
  stdin, pty, ptyCols, ptyRows })`. Input arrives through
  `appendStdinData`, and `STDIN_EOF` closes it. `onStdout` and `onStderr`
  report the writing pid; the daemon routes output to the session whose
  root pid is that pid's ancestor (`enumProcs`). `SIGNAL` maps to
  `signalProcess`, `RESIZE` to `ptyResize`.
- Returns the exit status as the kernel reports it: the exit code, or
  `128 + signum` for a signal death.
- Stays up until the container stops. A job's container is removed at the
  end of the job, so there is no idle timeout.

### Users

The runner runs `docker exec` as the image's user, and the native user is
root: the runner's mounts are owned by the host runner user, and root can
use them. The guest user is uid 1000 with gid 1000, as in upstream's
image, and the guest sees the shared mounts as owned by 1000. `setup-homebrew`'s
container branch (`chown` and `git config safe.directory`) then does what it
does upstream.

The guest root has `/.dockerenv`, so `setup-homebrew` takes its container
branch and sets `HOMEBREW_IN_CONTAINER=1`. The guest's `/etc/os-release`
answers the runner's OS check with Kandelo's ID, which is not `alpine`, so
the runner uses its glibc Node.

### Two images, as upstream builds one

Upstream publishes `ghcr.io/homebrew/brew` from Homebrew/brew's own
`docker.yml` workflow and `Dockerfile`, and its tap workflows name
`ghcr.io/homebrew/brew:main`. Kandelo does the same, in two layers:

- **The Kandelo base image** is a Kandelo machine: everything above except
  Homebrew. Its Dockerfile and build script live in Automattic/kandelo,
  because they build Kandelo.
- **`ghcr.io/kandelo-dev/brew`** is published by `kandelo-dev/brew`'s own
  `kandelo-docker.yml`. Upstream's `docker.yml` builds one Ubuntu image per
  release and architecture and merges their digests; rewriting it would be
  a large patch that conflicts whenever upstream changes it, so it stays
  disabled in the fork, and a separate fork-only workflow (like
  `follow-upstream.yml`) does the Kandelo build. The fork's
  `Dockerfile` keeps upstream's shape and Homebrew steps, but starts `FROM`
  the Kandelo base image, drops the `apt-get` and `useradd` block (the base
  image provides those programs and the user), and installs into
  `/usr/local`, Kandelo's prefix, not `/home/linuxbrew/.linuxbrew`. That is
  a fork patch rewriting a large part of the file, which the earlier plan
  ("change the `FROM` line") underestimated: upstream's file is written for
  Ubuntu throughout.

The tap's `tests.yml` matrix row then differs from upstream's only in the
owner, and names a moving tag as upstream does:

```yaml
container:
  image: ghcr.io/kandelo-dev/brew:main
```

Both images are published to the `kandelo-dev` organization's GitHub
Packages, as everything Homebrew- and packaging-related is
(`docs/agent-guidance/packages-and-builds.md`, "Homebrew and published
packages live in kandelo-dev"): this work is experimental, and its images
should not fill the Automattic organization.

### Building the base image

A multi-stage Dockerfile in Automattic/kandelo:

1. **Nix stage.** Builds the native closure: Node, the Kandelo host and
   daemon, `kandelo-cc`, and LLVM 23.1.3 from `flake.nix`'s
   `llvmPackages_23`. Delegation needs the native clang to be the exact
   version of the guest's, and Debian's or apt.llvm.org's LLVM 23 is a
   different point release.
2. **Shim stage.** Builds the shim with the Rust toolchain.
3. **Guest image stage.** Prepares the guest root: the developer SDK
   product, user 1000, and `/etc/homebrew/brew.env` with Kandelo's upstream
   settings, plus `HOMEBREW_TEST_TIMEOUT_SECS` (see "Test time" below)
   and, for now, `HOMEBREW_NO_VERIFY_ATTESTATIONS` (see "Bottle
   attestations" below).
4. **Final stage.** Debian slim, the Nix closure, the prepared guest image,
   the shim installed at every guest executable path, and `ENV PATH` set as
   upstream's image sets it.

It is built for `linux/amd64` (GitHub's runners) and `linux/arm64` (local
testing on Apple Silicon).

### Docker build steps run in the guest

In the fork's `Dockerfile`, each `RUN` starts `/bin/sh`, which is a shim, so
Homebrew's install steps (`git clone`, `brew tap`, `brew
install-bundler-gems`) run in the guest, as they should. Each `RUN` boots a
guest, and the guest root outside the shared paths is lost when the step
ends. So the fork's steps may change only shared paths, which they do:
Homebrew's repository, taps, gems and Cellar are all in `/usr/local`. What
the guest root needs (the user, `brew.env`) is in the base image.

### No lazy packages

A fresh guest loads a lazily referenced package the first time a program
from it runs; the first `sed` in a new guest took 11–14 s. In CI every job
starts a fresh container, so a lazy package costs that much in every job
that touches it. The guest image therefore has no lazy packages by default:
every package is resolved into the image when it is built. A package may
stay lazy only when it is rarely used in builds and expensive to carry, and
the Dockerfile names each such exception with its reason.

### Test time

Upstream's `brew test` stops a test after 5 minutes. ncurses' test took
11m24s in the guest (1m03s natively on the same machine), so `brew
test-bot` would fail it. Until Kandelo is fast enough, the base image's
`brew.env` sets `HOMEBREW_TEST_TIMEOUT_SECS`, which upstream's `test.rb`
reads. Upstream calls it private API and subject to change, so the image
build checks that `test.rb` still reads it. It hides slowness, so the
setting names the measurement it was chosen from, and is lowered as
process start and delegation get faster.

### Bottle attestations

`brew test-bot --only-formulae` sets `HOMEBREW_VERIFY_ATTESTATIONS` for
homebrew/core, which on Kandelo is kandelo-dev/homebrew-core. Homebrew
then installs `gh` from homebrew/core to check each bottle it pours
against Homebrew's own build attestations. Kandelo's homebrew/core has no
`gh` formula and Kandelo's bottles have no attestations, so test-bot
failed installing ncurses' dependencies. Until Kandelo attests its
bottles, the base image's `brew.env` sets upstream's
`HOMEBREW_NO_VERIFY_ATTESTATIONS`. This is temporary and must be
revisited: see "Verify Kandelo bottles' build attestations" in
[Future improvements](../future-improvements.md).

## Boundaries

- **Native programs cannot run guest programs by path except through a
  shim.** A guest-built wasm binary in `/__w` exec'd by a native process
  fails. Steps run through `bash`, which is a shim, so this affects only
  JavaScript actions that run a just-built program directly.
- **The guest root outside the shared paths is in memory.** It is lost when
  the container stops, which for a job container is the end of the job,
  and at the end of each `RUN` in a Docker build.
- **Docker Desktop bind mounts on macOS break delegated tools.** Landlock
  cannot load the LLVM plugin from a Docker Desktop shared directory.
  Local testing keeps the native closure inside the image, not on a bind
  mount.
- **No browser host.** The daemon uses the Node host only.

## Decisions and open questions

Decided with the maintainer:

- **Owner.** Everything is published to `kandelo-dev`.
- **Publisher and name.** `kandelo-dev/brew`'s `kandelo-docker.yml`
  publishes `ghcr.io/kandelo-dev/brew`, as upstream's `docker.yml` publishes
  `ghcr.io/homebrew/brew`.
- **Pinning.** The tap names `:main`, as upstream's workflows do.
- **Test time.** `HOMEBREW_TEST_TIMEOUT_SECS` in the image, as above.
- **Bottle attestations.** `HOMEBREW_NO_VERIFY_ATTESTATIONS` in the
  image for now, as above, to be revisited.
- **Bundler platform.** A lockfile records RubyGems' platform names, and
  RubyGems names any operating system outside its fixed list `unknown`, so
  Kandelo (`RUBY_PLATFORM` `wasm32-kandelo`) is `wasm32-unknown` to every
  RubyGems. Homebrew lists one lockfile platform per supported platform
  (no generic `ruby`) and installs its gems in frozen mode, so the fork's
  `Gemfile.lock` lists `wasm32-unknown`. A `wasm32-kandelo` line is
  rewritten by Bundler and fails frozen installs on every host. We may
  later propose `kandelo` to RubyGems, as WASI was added (rubygems#7629).
- **Ruby version.** Kandelo's Ruby follows the version of Homebrew's
  portable Ruby (4.0.10, with Bundler 4.0.20). With an older Bundler,
  Bundler restarts itself to the lockfile's version and loses the
  `BUNDLE_GEMFILE` Homebrew set after loading it.

- **Who publishes the base image.** `kandelo-dev/brew`'s
  `kandelo-docker.yml` builds `ghcr.io/kandelo-dev/brew/kandelo-ci-base:<revision>`
  in a job before the `brew` image, once per pinned Automattic/kandelo
  revision. Automattic/kandelo is public, so the checkout needs no token,
  and the job pushes with the fork's own `GITHUB_TOKEN`. The tap is not
  used: its workflows are only the ones `brew tap-new` generates. Moving to
  a newer Kandelo is a commit to the fork that changes the pin.
- **Where the guest is built.** Kandelo has no remote package cache, so a
  CI build of the base image would build every guest package from source,
  clang included, which takes longer than a 4-core GitHub runner's six
  hours. The guest (the directory `build-ci-base-image.sh` prepares: root
  filesystem, kernel and guest program list) is WebAssembly and the same
  for every platform, so a maintainer builds it and uploads it as the
  fork's prerelease `kandelo-ci-guest-<revision>`. The workflow downloads
  it and builds only the native half, with `--guest`.
- **Why the images are public.** GitHub Packages creates a package public,
  linked to its repository, only when its name starts with the public
  repository's name, the repository's own `GITHUB_TOKEN` first
  pushes it, and it carries `org.opencontainers.image.source` naming the
  repository. The base image is therefore `brew/kandelo-ci-base`, not
  `kandelo-ci-base`, and the guest is a release asset rather than a package
  pushed with a personal token: both of those were created private. The
  same rule is why the fork keeps the `homebrew-` prefix in bottle package
  names.
- **`/tmp`.** A host mount at exactly `/tmp` replaces the kernel's tmpfs
  there, so the container's `/tmp` is the guest's and Homebrew's builds in
  `HOMEBREW_TEMP` are delegated (Automattic/kandelo#1977).

## Validation plan

A local test replays the runner exactly, without GitHub:

1. `docker create --entrypoint tail` with the runner's mounts, using a
   directory laid out like a runner's work tree and a real `node24`
   externals directory.
2. `docker exec ... sh -c "cat /etc/*release | grep ^ID"` and check the ID.
3. Run `setup-homebrew`'s `main.mts` with `/__e/node24/bin/node` and the
   environment GitHub sets, then check `brew config`, `HOMEBREW_IN_CONTAINER`
   and the `gems-path` output.
4. Run the tap's `tests.yml` steps as `docker exec ... bash -e` scripts:
   `brew test-bot --only-cleanup-before`, `--only-setup`,
   `--only-tap-syntax`, and `--only-formulae` for ncurses.
5. `tar` the `gems-path` natively, as `actions/cache` does, and restore it
   into a new container.

On amd64 the same sequence then runs in a real GitHub job on a branch of the
tap. The sdk-sandbox Linux CI job (Landlock) covers delegation on Linux.

## Implementation steps

1. Shim crate, with tests against a fake daemon.
2. Daemon in `host/`, with tests for streaming, signals, exit statuses and
   lazy start under concurrent shims.
3. Base image Dockerfile and build script, multi-arch.
4. The fork's `Dockerfile` on the base image, as a `kandelo-dev/brew` patch.
5. The local runner-replay test above.
6. The fork's `kandelo-docker.yml`: a base image job from the pinned
   Kandelo commit, then the `brew` image.
7. The tap's `tests.yml` image name.
