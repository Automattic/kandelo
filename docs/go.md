# Build and run a Go program

The experimental Go SDK builds pure-Go programs for `kandelo/wasm32` on a
development machine. The setup script checks out a pinned revision of upstream
Go and applies the [Go patches](../sdk/go/patches/) in order. It then adds
the files in [`sdk/go/generated`](../sdk/go/generated/), which
`cargo xtask dump-abi` generates from Kandelo's Rust ABI definitions: the
runtime's syscall channel layout, the rt_sigreturn values its signal code passes
the kernel, and the program ABI version and contract digest that the linker
writes into every program. The ABI check fails when they drift. The toolchain
version identifies the patched source tree. Build with the toolchain of the
Kandelo checkout that will run your program: another ABI is refused.

Go executables use the existing Kandelo process and thread entry points. The
linker emits passive static data for the process initializer, and new Go threads
attach to that initialized memory through Kandelo's dynamic thread slots.

## Quickstart

From a Kandelo checkout with Nix, build the pinned compiler and enter the SDK
shell:

```sh
git submodule update --init --recursive
scripts/dev-shell.sh scripts/setup-kandelo-go.sh "$PWD/.scratch/go-sdk"
scripts/dev-shell.sh bash
export KANDELO_GO_ROOT="$PWD/.scratch/go-sdk/go"
wasm32-kandelo-go version
```

The setup command expects a new directory. Use its printed
`KANDELO_GO_ROOT` for subsequent SDK shells.

In the same shell, save the repository path and create a module:

```sh
repo="$PWD"
mkdir -p "$repo/.scratch/go-example"
cd "$repo/.scratch/go-example"
wasm32-kandelo-go mod init example.com/hello
cat > main.go <<'GO'
package main

import "fmt"

func main() { fmt.Println("Hello, Kandelo") }
GO
wasm32-kandelo-go build -trimpath -o hello.wasm .
cd "$repo"
```

On Node.js, build the runtime and run the program with the example runner:

```sh
npm ci
./run.sh setup
npx tsx examples/run-example.ts "$repo/.scratch/go-example/hello.wasm"
```

For a browser, run `./run.sh browser` from the repository and open the
shell. [Send](../docs-site/guide/moving-files.md#bring-files-into-kandelo)
`hello.wasm` to it and execute the file from the guest terminal:

```sh
cd ~/Downloads
chmod +x hello.wasm
./hello.wasm
```

Both commands should print `Hello, Kandelo`.

## Build inside Kandelo

The Kandelo shell includes the experimental `go` command, its matching
compiler, assembler, and linker, and the standard-library sources for
`kandelo/wasm32`. Open the shell from `./run.sh browser`, then run these
commands at the Kandelo prompt.

```sh
mkdir -p "$HOME/go-hello"
cd "$HOME/go-hello"
export GOTOOLCHAIN=local GOPROXY=off GOSUMDB=off CGO_ENABLED=0
go telemetry off
go mod init example.com/hello
cat > main.go <<'GO'
package main

import "fmt"

func main() { fmt.Println("Hello, Kandelo") }
GO
go build -p 1 -trimpath -o hello.wasm .
./hello.wasm
```

`go build` compiles the standard library on the first build. The cold build
took several minutes with `-p 1` on the development machine. Keep the build
cache between runs to reuse those outputs. Go needs writable temporary and
cache directories. Use `-p 1` to limit the number of simultaneous tool
processes.

The shell host loads the roughly 34 MiB Go archive on first use. For a
fully offline session, provide the shell image and the lazy assets the
commands use ahead of time. This quickstart uses `go.zip` and
`coreutils.wasm`, which provides `mkdir` and `cat`.

The example uses only the packaged standard library. An offline module
with extra dependencies needs those sources vendored or present in its
module cache. Use the packaged toolchain with `GOTOOLCHAIN=local`.

## Scope

The SDK selects `GOOS=kandelo GOARCH=wasm32` and disables cgo. Start with
pure-Go modules whose dependencies support this target. Modules with
OS-specific code can require a Kandelo port. The guest package covers
in-guest `go build` for `kandelo/wasm32`. Additional Go tools and automatic
toolchain switching are outside this iteration.

Package `syscall` issues Kandelo syscalls through `Syscall` and
`RawSyscall`, so modules can call the kernel directly. Each argument fills
one 64-bit word of the syscall channel. A syscall that splits a 64-bit
value into two words needs a wrapper, as `golang.org/x/sys/unix` provides.
The runtime installs its signal handlers with `SA_RESTART`, as it does on
Linux, the BSDs and macOS, so the kernel runs an interrupted call such as a
blocking `read` again instead of returning `EINTR`; calls POSIX answers
with `EINTR` under `SA_RESTART`, such as `connect` and `nanosleep`, still
return it.
`net` resolves host names through the kernel's resolver, as Kandelo's C
library does. `crypto/x509` reads the system roots from
`/etc/ssl/certs/ca-certificates.crt` or `/etc/ssl/cert.pem`, which the
`ca-certificates` package installs.

### Port Go dependencies

The SDK carries ports of two modules that most Unix programs need:
`golang.org/x/sys` (`sdk/go/x-sys`) and `golang.org/x/term`
(`sdk/go/x-term`). Each is a patch series for one upstream release, named
in its `upstream.env`.

The `x/sys` port is generated as upstream generates its other ports.
`mkall.sh` runs `mkerrors.sh`, `mksysnum_kandelo.sh`, `mksyscall.go
-kandelo` and `cgo -godefs` against the Kandelo sysroot. `mkerrors.sh`
builds a small C program for its error and signal strings, and the program
runs in a Kandelo kernel. The generated files are not checked in.

A Go package recipe sources `scripts/kandelo-go-package.sh`:

- `kandelo_go_prepare_toolchain` builds the patched Go toolchain from the
  recipe's `upstream_go` Git input.
- `kandelo_go_port_x_sys <src>` generates the port from the `x_sys` Git
  input and substitutes it for the module the package vendors.
- `kandelo_go_port_x_term <src>` does the same for `x/term`.

The recipe depends on `kernel@0.1.0` and lists `cargo:host-wasmtime` among
its inputs. Each substitution is a `go.mod` replacement under
`_kandelo/`, so the binary's build information names the port.
`packages/registry/skopeo` is the reference recipe.

A package that vendors a different release of either module fails the
build. Port that release in `sdk/go` rather than mixing releases. Other
dependencies that name operating systems explicitly need package patches.
Prefer the `unix` build constraint where the code is plain POSIX. Name
`kandelo` only where an OS-specific value forces it, such as the termios
ioctl request (`TCGETS` on Kandelo). See `packages/registry/skopeo/patches` for examples.

Some `syscall` interfaces still differ from other Unix ports. `Stat_t`
reports times as nanosecond counts, as on `wasip1`, rather than as
`Timespec` fields. `Sendmsg`, `Recvmsg`, `Sendto` and `Recvfrom` return
`ENOSYS`, so Go code cannot yet pass descriptors over Unix sockets or use
datagram sockets. `go version -m` cannot read the build information of a
Wasm executable.

Idle Go threads, and a thread waiting for a thread it created to start, park
in the kernel's `futex`, as on Linux, so exec, exit and signals reach them as
they reach blocked C threads. Each futex call is a
syscall to the kernel, so a thread waking an idle thread issues the wake only
when that thread has already parked; Linux wakes unconditionally because a
wake with no waiter costs it almost nothing. A goroutine that enters a
syscall keeps its thread's P, as on Linux; if the call blocks, the runtime's
`sysmon` thread hands the P to another thread so other goroutines keep
running.

The Go scheduler defaults to `GOMAXPROCS=1`. `runtime.NumCPU` reports the
processors the kernel reports through `sched_getaffinity`, as on Linux (see
`sched_getaffinity()` in [POSIX status](posix-status.md)), but unlike on
Linux the default does not follow it. Each Go thread is a Worker, so starting
and waking threads costs far more than on Linux. On a host reporting 18
processors, defaulting to that count ran eight CPU-bound goroutines 40-56%
faster but started programs 20-33% slower and handed goroutines between
threads 55-65% slower. Revisit the default once switching threads is about as
cheap as on Linux. Set `GOMAXPROCS` in the guest environment or call
`runtime.GOMAXPROCS` to adjust how many threads can run Go code at once. The
compiler inserts scheduler checks in user loops so a call-free loop can yield
for a pending scheduling or GC request. The runtime still uses cooperative
checkpoints. For comparison when profiling, build with
`GOEXPERIMENT=nopreemptibleloops` to disable the loop checks.

### Parallelism for embeddings

An embedding that has reserved a budget for a Go process can use
`goRuntimeEnv` from the SDK's `go-runtime-env.js` to prepare the process's
environment. The helper takes an explicit per-process budget and a host
hint, uses the smaller value and preserves any existing `GOMAXPROCS` entry.
With either input unavailable it chooses `1`. The embedding should account
for other guests and threads blocked in syscalls when setting that budget.

```js
import { goRuntimeEnv } from "@kandelo/sdk/go-runtime-env.js";

const env = goRuntimeEnv(guestEnv, {
  hostHint: navigator.hardwareConcurrency,
  budget: 2,
});
await kernel.spawn(programPath, [programPath], { env });
```

On Node.js, use `availableParallelism()` from `node:os` as the hint. CPU
hints estimate potential parallelism. Worker and memory limits still apply.
Rebuild programs with the matching SDK after a program ABI change.

## Validation

`tests/go/hello` is a minimal module for checking a normal `go build`.
`tests/go/sdk-probe` is a standalone module that exercises goroutines, GC,
thread startup and retirement, file I/O, loopback TCP, subprocess execution,
`syscall.Exec`, raw `syscall.Syscall` calls, a read that continues
after an `SA_RESTART` handler, errno text, resource limits,
`SCM_RIGHTS` message encoding, system certificate roots and SIGTERM
delivery. The matrix checks `GOMAXPROCS` values of `1`, `2`, and
`4`, a budgeted host default, `runtime.NumCPU` against the host's processor
count, and scheduler and GC progress during a
call-free loop at `1`. The Node test also runs the probe on a `direct-entry`
kernel and checks that its eligible syscalls ran in its own Workers: the Go
runtime submits system calls through `kandelo.syscall-submit.v2`, as libc
does (see [program extensions](program-extensions.md#syscall-submit-version-2)).
Those calls include the runtime's clock readings and `fstat`, which it sends
in the [record form](in-thread-kernel.md#which-calls-run-in-the-process-worker)
libc uses, and its short waits (`usleep`), which are `nanosleep` calls.
From the repository root in the SDK shell, prepare the browser products
and run the same executable on all four hosts:

```sh
./run.sh prepare-browser
export KANDELO_RESOLUTION_POLICY=source-only-v1
export KANDELO_SOURCE_ONLY_BINARY_ROOT="$PWD/local-binaries/source-only-v1"
export KANDELO_GO_SDK_PROBE="$PWD/.scratch/go-sdk-probe.wasm"
(cd tests/go/sdk-probe && wasm32-kandelo-go build -trimpath -o "$KANDELO_GO_SDK_PROBE" .)
(cd host && npx vitest run test/go-sdk.test.ts)
(cd apps/browser-demos && npx playwright test test/go-sdk.spec.ts \
    --project=chromium --project=firefox --project=webkit --workers=1)
```

The guest build acceptance test starts with an empty Go build cache, runs
`go build` in the shell, and runs the output in the same guest. It checks
that the guest invokes the packaged compiler, assembler, and linker and
that the result carries the kernel's program ABI contract.
The tests run on Node.js, Chromium, Firefox, and WebKit. With the source-only
build environment above, run them from the repository root:

```sh
(cd host && npx vitest run test/go-in-guest.test.ts)
(cd apps/browser-demos && npx playwright test test/go-in-guest.spec.ts \
    --project=chromium --project=firefox --project=webkit --workers=1)
```
