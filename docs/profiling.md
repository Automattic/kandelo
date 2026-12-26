# Profiling and Benchmarking

This document covers Kandelo's performance measurement tools: a runtime syscall profiler for detailed per-syscall analysis, and a benchmark suite for repeatable cross-host comparisons.

## Incremental performance investigations

Start with a profile of an already built, identified runtime. A suspected
copy, comparison, allocation, scheduling or presentation cost can often be
isolated with the production helper and representative inputs before any
kernel, SDK or package rebuild. Keep profiling separate from uninstrumented
timing. Capture input sizes, equal/changed cases, warm-up, round order,
clock resolution, engine version, source hashes and concurrent load. Include
per-call setup such as native instance construction when production pays it.
These observations select candidates; they do not establish desktop latency,
memory reclamation or a benefit over the merge destination.

Reuse one provisioned experimental checkout. For a host-only theory, use its
existing compatible kernel and guest fixtures. Vite consumes the source
without rebuilding the SDK; tests that load the distribution use:

```bash
scripts/dev-shell.sh npm --prefix host run build
```

For a kernel-body change, build the normal kernel target and check the ABI
and generated outputs appropriate to that change. A changed program contract
requires rebuilding the affected SDK/program/image artifacts. An unchanged
contract does not authorize serving an outdated package cache key: resolve
freshness normally, or identify a deliberately retained compatible input as
an explicit test fixture. Keep its original source and artifact identities.
When SDK provisioning is necessary and inputs are unchanged, the supported
`build-musl.sh --ensure --arch wasm32posix` / `--arch wasm64posix` paths check
freshness before building; do not unconditionally rebuild an installed SDK
for a host-only experiment.

Freeze source while a run is active, and stop the temporary experimental
server before the next edit. Keep user previews immutable. Promote promising
candidates through a complete normal preview build, real desktop workloads,
Node/browser benchmarks and required correctness/memory/conformance gates.
State experimental availability separately from completed validation.

## Fork instrumenter package comparisons

Use the SDK's original linked Wasm, preserving compiler facts and instruction
offsets. Capture it before instrumentation or any later Binaryen pass. Record
package versions, source hashes and the link recipe. The current instrumenter
has one native implementation; archived Walrus comparisons are recorded in
[the package comparison report](measurements/2026-10-25-native-instrumentation-comparison.md).
Reproducing those historical comparisons requires the source commit recorded
in that report.

For current memory and cache measurements, build the `memory_comparison`
example with the host `instrumenter` profile through `scripts/dev-shell.sh`.
Its native-only command measures immutable input snapshot, transform,
validation, publication and checksums, excluding Binaryen and guest execution:

```bash
scripts/dev-shell.sh target/aarch64-apple-darwin/instrumenter/examples/memory_comparison \
  measure instrument .scratch/package-inputs/bash.wasm .scratch/bash-native.wasm
```

`scripts/profile-fork-instrument-cache.py` compares cache budgets using fresh
serial processes, separate cache diagnostics and independent Node compilation
and artifact checks. Use a new output directory and an otherwise quiet macOS
machine. Physical-memory measurements use the OS lifetime peak; requested Rust
allocations are reported separately. The default guard is 16 GiB and the
per-process deadline is 30 minutes. These subsystem measurements do not measure
package build time or Node/browser application performance.

## Program workloads

Use `xtask perf-program` for a local Wasm executable or a named package
workload. Use a fixture image with the workload's dependencies and guest
inputs embedded. The runner stages each executable at its guest path and
starts each sample with fresh guest state. Image staging and machine boot
are outside the timer. Run inside `scripts/dev-shell.sh bash`.

```bash
host_target="$(rustc -vV | awk '/^host:/ {print $2}')"
cargo run -q -p xtask --target "$host_target" -- perf-program \
  --image ./test-rootfs.kandelo-disk --program ./build/tool.wasm \
  --guest-path /usr/bin/tool --variant candidate=./build/tool-next.wasm \
  --rounds 12 -- /usr/bin/tool /fixtures/input.dat
```

The runner defaults to the Node host. Use `--host browser` for the browser
host and `--browser-runtime chromium|firefox|webkit` to select its runtime
(default Chromium). The kernel comes from the binary resolver and the
image writer comes from `local-binaries/kandelo_image_module32.wasm`.
Use `--kernel` and `--image-writer` to select exact fixture artifacts.

A package can declare workloads in `benchmarks.toml` beside its recipe.
Specify the affected outputs, their guest paths, the guest argv and the
expected result. An optional `fixture_dir` is installed at `/fixtures`.
The declaration is portable across hosts and browser runtimes.
See [the Bash workload](../packages/registry/bash/benchmarks.toml).

```bash
cargo run -q -p xtask --target "$host_target" -- perf-program \
  --package bash --output bash.wasm --workload subshells \
  --image ./test-rootfs.kandelo-disk --program ./bash.wasm
```

`xtask audit-fork-optimization` runs matching package workloads
against its baseline and candidates after measuring their binaries.
Use `KANDELO_PERF_IMAGE`, `KANDELO_PERF_KERNEL` and
`KANDELO_PERF_IMAGE_WRITER` to select exact fixtures. Set
`KANDELO_PERF_HOST` and `KANDELO_PERF_BROWSER_RUNTIME` to select the
environment, and `KANDELO_PERF_ROUNDS` to set the round count. The audit
reports missing fixture artifacts as skips. Guest correctness failures on
the selected host or runtime fail the workload.

The runner prints a fresh gitignored `.scratch/perf/` directory by
default. Use `--out-dir` to choose a new directory. The fork audit uses
`perf/` beneath its output directory. Each workload records artifact
hashes, environment, median time and per-round samples with guest output.
The runner interleaves variants across rounds and treats timing as
measurement evidence. A sample with a wrong result fails the run.

## Syscall Profiler

The host runtime includes a built-in syscall profiler that measures every syscall handled by the kernel worker. It is zero-cost when disabled — no data structures are allocated and no timing code runs. Calls the in-thread kernel runs in a process Worker (`docs/in-thread-kernel.md`) never reach the kernel worker, so the profiler does not see them; `getDirectSyscallCounts()` counts them per syscall.

### Enabling

Set the `WASM_POSIX_PROFILE` environment variable before starting the kernel:

```bash
scripts/dev-shell.sh env WASM_POSIX_PROFILE=1 \
  npx tsx examples/run-example.ts hello
```

### Collecting Results

The profiler accumulates data in memory. Call `dumpProfile()` on the kernel worker instance to print results to stderr:

```typescript
import { KernelWorker } from "kandelo/host";

const kernel = new KernelWorker(/* ... */);
// ... run workload ...
kernel.dumpProfile();
```

A common pattern is to dump on SIGINT so you can interrupt a long-running program:

```typescript
process.on("SIGINT", () => {
  kernel.dumpProfile();
  process.exit();
});
```

### Output Format

```
=== Syscall Profile ===
Syscall       Count     Time(ms)    Avg(ms)    Retries
----------------------------------------------------
4                50        12.34      0.247          0
3                30         8.21      0.274          5
63               20         3.45      0.173          2
----------------------------------------------------
TOTAL           100        23.00      0.230          7
Pending pipe readers: 0, writers: 0
=== End Profile ===
```

Columns:

| Column | Meaning |
|--------|---------|
| **Syscall** | Linux syscall number (e.g., 3 = read, 4 = write, 63 = pread64). See `crates/shared/src/syscall_number.rs` for the full mapping. |
| **Count** | Total number of times this syscall was invoked. |
| **Time(ms)** | Cumulative wall-clock time spent handling this syscall, including kernel Wasm execution and host I/O. |
| **Avg(ms)** | Average time per call (`Time / Count`). |
| **Retries** | Number of times a blocking syscall (read/write on pipes/sockets, accept, or conflicting F_SETLKW) returned EAGAIN and was re-queued for retry. ENOLCK is a completed failure and is not counted as a retry. High retry counts indicate contention or slow producers/consumers. |

Results are sorted by total time (highest first), so the most expensive syscalls appear at the top.

The footer shows pending pipe reader/writer counts — non-zero values at shutdown may indicate leaked pipes or unfinished I/O.

### Limitations

- Only available in Node.js (relies on `process.env`).
- Measures host-side wall-clock time, which includes both kernel Wasm execution and any host I/O (filesystem, network). It does not isolate kernel computation from host latency.
- Retry counts track how often a syscall was re-queued due to EAGAIN, not the total number of underlying host retries.

The syscall trace subscription is independent of the timing profiler. Call
`subscribeSyscalls()` on a running Node or browser kernel host to receive trace
events. The returned function removes the subscription. Host shutdown or
worker failure clears subscriptions and stops trace polling automatically.

The kernel itself records the trace (`crates/runtime-core/src/syscall_trace.rs`):
every channel syscall and every call the in-thread kernel runs in a process
Worker. While a subscription is active, each call is timestamped and its
arguments are decoded from guest memory at the call; the kernel keeps the
last 4096 such records and drops older ones, and the host drains them every
250 ms. With no subscription the kernel only keeps each process's last 30
calls as raw numbers and arguments, which costs no clock read or
guest-memory read per call. The kernel Worker prints them when a process
fails, decoding them then, so a string or buffer argument shows what guest
memory holds at the report, not necessarily what the call saw.

## Kernel Worker allocation profile

On Node, `KANDELO_HEAP_PROFILE=<file>` makes the kernel Worker run V8's
sampling heap profiler and write the profile to `<file>` when the host shuts
down. The profile counts objects that were already collected, so it shows
the garbage each syscall leaves behind, not only what is still live. Open the
file in Chrome DevTools (Memory panel, load profile) to see bytes allocated
per call site.

```bash
KANDELO_HEAP_PROFILE=$PWD/kernel.heapprofile npx tsx examples/run-example.ts <program.wasm>
```

Divide a call site's bytes by the number of syscalls the program made for a
per-syscall figure, and count the program's syscalls exactly: a benchmark
that warms up and repeats rounds makes more calls than its iteration count.

## Benchmark Suite

The benchmark suite runs reproducible workloads on both Node.js and browser hosts, producing JSON results that can be compared across runs.

### Prerequisites

Build the kernel and benchmark programs:

```bash
./run.sh setup
scripts/dev-shell.sh bash scripts/build-programs.sh
```

`./run.sh setup` provisions and checks both musl sysroots. The normal product
build does not create the unpacked local WordPress tree consumed by the Node
benchmark. Prepare that additional input in each comparison checkout:

```bash
scripts/dev-shell.sh bash packages/registry/wordpress/setup.sh
```

Some suites require additional binaries:

| Suite | Requires |
|-------|----------|
| `syscall-io` | Base sysroot + benchmark programs |
| `stdin-throughput`, `input-delivery` | Base sysroot + benchmark programs |
| `process-lifecycle` | Base sysroot + benchmark programs |
| `spawn-scratch` | Benchmark programs; supplies both executables and uses an empty VFS |
| `go-runtime` | `benchmarks/wasm/go-bench.wasm`, built with the Kandelo Go toolchain (see [go-runtime](#go-runtime)) |
| `wordpress` | PHP and unpacked WordPress for Node; the WordPress VFS image for browser |
| `mariadb-aria`, `mariadb-innodb` | wasm32 MariaDB programs; MariaDB VFS image for browser |
| `mariadb-aria-64`, `mariadb-innodb-64` | wasm64 MariaDB programs; wasm64 MariaDB VFS image for browser |

Prepare the browser application images through the local build graph. The
MariaDB images are test fixtures. Build both architectures so the browser
runner can resolve and verify them alongside WordPress:

```bash
./run.sh build wp-vfs mariadb-vfs mariadb64-vfs
```

These targets publish the images through the same SourceOnly projection. For
Node-only runs, `./run.sh build php mariadb mariadb64` supplies the executables
for the WordPress and database suites.

Browser benchmark extraction completes positive short reads in at most
64 KiB windows and fails on premature EOF or invalid progress. The returned
whole executable is caller-owned input to compilation, not filesystem cache
memory. A zero-filled unread suffix must never be timed as a valid program.

Application benchmark suites fail if their required binaries are not found. A
missing artifact means the suite did not measure its workload; build
the prerequisite before running it.

### Running Benchmarks

```bash
# All suites on Node.js (3 rounds each, reports median)
scripts/dev-shell.sh npx tsx benchmarks/run.ts

# All suites in every supported browser: Chromium, Firefox and WebKit
# (via Playwright), one results file per engine
scripts/dev-shell.sh npx tsx benchmarks/run.ts --host=browser

# One engine
scripts/dev-shell.sh npx tsx benchmarks/run.ts --host=browser --browser-runtime=webkit

# Single suite
scripts/dev-shell.sh npx tsx benchmarks/run.ts --suite=syscall-io

# More rounds for stability
scripts/dev-shell.sh npx tsx benchmarks/run.ts --rounds=5

# Combine options
scripts/dev-shell.sh npx tsx benchmarks/run.ts --host=browser --suite=process-lifecycle --rounds=5

# Focused host-to-kernel spawn scratch evidence
scripts/dev-shell.sh npx tsx benchmarks/run.ts --suite=spawn-scratch --rounds=3
scripts/dev-shell.sh npx tsx benchmarks/run.ts --host=browser --suite=spawn-scratch --rounds=3
```

Results are saved as JSON in `benchmarks/results/`. A browser run writes one
file per engine (`benchmark-browser-<engine>-<time>.json`), which records the
engine and its version; compare files of the same engine. Engines differ
widely (Firefox and WebKit are often slower than Chromium), so a result from
one engine says nothing about another.

Each result records the selected benchmark artifact paths, sizes, and SHA-256
digests for that host's measurements. The application evidence covers
the PHP/opcache inputs, Node WordPress source/config/router, browser WordPress
and MariaDB VFS images, and each Node MariaDB architecture's server, client,
and bootstrap SQL. The WordPress source-tree digest follows source symlinks but
excludes runtime-owned `wp-content/database` state and `wp-content/debug.log`.
Resolver-selected paths are retained alongside the logical artifact names;
browser VFS evidence reflects the public asset that the benchmark page selects
first. Kernel fingerprints use the same policy-aware binary resolver as each
host. Node rootfs evidence records which of the runtime's `rootfs.kandelo-disk` then
`programs/rootfs.kandelo-disk` fallback requests won, and is required for the
`syscall-io` and established `process-lifecycle` suites that boot that default
image. The Node `spawn-scratch` suite supplies both of its executables and
explicitly uses an empty VFS, so it neither resolves nor records a rootfs.
Browser benchmarks do not record or require the default rootfs because they
boot generated empty or app images.
Node static benchmark Wasm inputs are required only by the selected suite that
consumes them. The browser benchmark page imports its C micro Wasm URLs at
module load, so every runnable browser suite requires all of them;
`exec-bench.wasm` remains Node-only, and `go-bench.wasm` is loaded and required
only by `go-runtime`.
After printing the artifact report, the runner stops before workloads when a
required, selected input is missing.

Results also fingerprint `host/src`. Node results fingerprint the compiled
worker bundle and reject a bundle whose recorded TypeScript input content does
not match the current source. `gitHead` and `gitRef` do not record worktree
dirtiness, so benchmark-relevant sources and rebuilt artifacts must match the
exact committed final head. Preserve and report unrelated user-owned worktree
or submodule changes rather than cleaning them to manufacture a globally clean
status.

### Available Suites

#### syscall-io

Measures raw I/O throughput, syscall round-trip overhead, and advisory-lock
manager operations. The lock workload uses OFD locks so an independently opened
descriptor can perform a real conflicting lookup without including a fork in
the timed region. One shape holds one to three separated records on each of 64
files (127 total records); the other holds 256 separated ranges on one file.
The 64-file shape retains 128 OFDs, which still exercises file-index
selection at scale. (The counts were chosen to fit the former browser
filesystem's 160-handle ceiling; the in-kernel filesystems that replaced it
have no fixed handle table.)
These counts fit both sides of a before/after comparison with the former fixed
table. They are performance workloads, not substitutes for the 4096-record
capacity tests.

| Metric | Unit | What it measures |
|--------|------|------------------|
| `pipe_mbps` | MB/s | Write 1 MB through a pipe (fork + read/write loop) |
| `file_write_mbps` | MB/s | Write 1 MB to a file |
| `file_read_mbps` | MB/s | Read 1 MB from a file |
| `syscall_latency_us` | microseconds | Average `getpid()` round-trip over 1000 calls |
| `poll_ready_us_per_op`, `epoll_ready_us_per_op` | microseconds/operation | A timed wait whose descriptor is already ready |
| `poll_timeout_us_per_op`, `select_timeout_us_per_op` | microseconds/operation | A 1 ms timed wait that runs to expiry, the millisecond included |
| `nanosleep_100us_us`, `nanosleep_1ms_us` | microseconds | How long a `nanosleep()` of 100 µs or 1 ms takes, the requested time included |
| `lock_first_use_us` | microseconds | A process's first lock calls: one write lock, one conflict query, one replacement and one unlock together |
| `lock_many_files_acquire_warm_us_per_op` | microseconds/operation | Acquire separated write locks across 64 files with one to three records each |
| `lock_many_files_conflict_warm_us_per_op` | microseconds/operation | Find each many-file lock from an independently opened OFD |
| `lock_many_files_replace_warm_us_per_op` | microseconds/operation | Replace each many-file write lock with a read lock under the same OFD owner |
| `lock_many_files_unlock_warm_us_per_op` | microseconds/operation | Unlock each many-file record |
| `lock_dense_file_acquire_warm_us_per_op` | microseconds/operation | Acquire 256 separated write ranges on one file |
| `lock_dense_file_conflict_warm_us_per_op` | microseconds/operation | Find each dense-file lock from an independently opened OFD |
| `lock_dense_file_replace_warm_us_per_op` | microseconds/operation | Replace each dense-file write range with a read range under the same OFD owner |
| `lock_dense_file_unlock_warm_us_per_op` | microseconds/operation | Unlock each dense-file range |

The `_warm_` lock metrics exclude first use. Lock calls run in the process
Worker ([in-thread kernel](in-thread-kernel.md#first-use)), whose engine
compiles each kernel function on its first call. Each case therefore runs 16
times untimed, then its times are averaged over 16 more. The first calls are
reported alone, as `lock_first_use_us`. Results from before this split call
the metrics `lock_many_files_acquire_us_per_op` and so on; those include first
use and cannot be compared with the warmed ones.

On the Node host, all but the timed-wait and warmed lock metrics measure
warm-up, not steady-state cost. Each program gets a fresh kernel worker and
times 1000 operations or fewer, often under 50 ms, which has two consequences:

- The kernel worker's JavaScript is still being compiled while it is timed.
  On one binary the 1000-call `getpid()` window ranged from about 300,000 to
  480,000 retired instructions per call, depending on when V8's background
  threads got CPU, against about 200,000 once warm. Background load moves
  this suite far more than the long-running ones, and `--rounds` does not
  remove that: it takes a median inside one parent process.
- A single garbage collection can outweigh a phase. When lock calls still
  went to the kernel worker, its collection during the lock workload took
  about 7 ms and a 127-operation phase about 5 to 10 ms, so a small change
  in startup allocation moved that collection into or out of the phase and
  changed its metric two to three times. The move from Node.js 24.17 to
  24.18 did this with no measurable change in the cost of a syscall.

Before attributing a difference in this suite to a runtime, toolchain or
host change:

- alternate several invocations per side, include an identical A/A arm and
  record the load;
- check whether a collection moved, by repeating both sides as
  `npx tsx --min-semi-space-size=64 --max-semi-space-size=64 benchmarks/run.ts`
  (a difference that disappears was a displaced collection);
- compare warm-up work with kernel-worker instruction counts under
  `node --single-threaded`, which compiles and collects synchronously.

Keep those diagnostics separate from timed results.

For a focused advisory-lock comparison, run the same benchmark source and
round count before and after the change on both hosts. Rebuild the guest
artifact for each side's ABI epoch; an ABI 39 benchmark must not be reused with
an ABI 40 kernel, or vice versa:

```bash
scripts/dev-shell.sh npx tsx benchmarks/run.ts --suite=syscall-io --rounds=3
scripts/dev-shell.sh npx tsx benchmarks/run.ts --host=browser --suite=syscall-io --rounds=3
```

The complete Node and browser suite is still required before making a broad
performance or no-regression claim. Adding these cases does not itself establish
that the lock-manager migration is faster, slower, or neutral.

The current lock benchmark runs each phase once per fresh guest. Its
`gettimeofday()` timer uses the browser's millisecond-resolution realtime
clock: one millisecond changes a 256-operation result by 3.90625
microseconds per operation. More fresh-machine rounds do not measure
sustained locking in one machine. Garbage collection can also move
between phases when preceding file creation and teardown change.

To investigate a phase regression, retain the original first-pass result
and compare it with a separate repeated-cycle diagnostic using
`CLOCK_MONOTONIC`. Report the iteration counts and warm-up exclusion
explicitly; inspect worker CPU profiles for collection and scheduling
costs before attributing the difference to the Rust lock manager.

For a cold timing-resolution check, a separate diagnostic can change only
the clock while retaining the original one-pass guest workload. Keep those
results separate from sustained cycles and the original realtime results.
Alternate baseline/candidate order across fresh workers, and disclose any
shared parent or browser process instead of treating workers as independent
parent-process launches.

Do not directly align Node monotonic timestamps with V8 CPU-profile
timestamps: their clock origins can differ. Calibrate each worker profile
with a marker visible in both clocks before attributing samples to guest
phases. Profiling overhead and collection samples are diagnostic evidence;
fewer constructed objects alone do not prove shorter collection pauses.
Inspect weak-table entry lifetime as well as allocation volume: unreachable
pointer registrations can leave private lease graphs for later collection.
Remove synchronous authority promptly when its lease ends, preserving all
range and revocation checks. When sampling JavaScript allocations, verify
whether the profiler retains collected objects in its samples; a default
live-object profile cannot measure short-lived allocation traffic. Report
sampled allocation separately from exact byte counts and timed benchmarks.
Before accepting a full-suite result, verify the actual suite count and
nonempty metrics; omit `--suite` to select all suites.

#### process-lifecycle

Measures process management primitives against the default Node rootfs. The
suite keeps that established environment so a focused scratch measurement
cannot silently change the meaning of the hello/fork/exec/clone results.

| Metric | Unit | What it measures |
|--------|------|------------------|
| `hello_start_ms` | ms | Cold start: load Wasm + run hello world to exit |
| `fork_ms` | ms | Fork a child + wait for it to exit |
| `exec_ms` | ms | Exec a new program |
| `clone_ms` | ms | Create a thread via clone |

#### spawn-scratch

Measures `posix_spawn` transport latency and the retained kernel-owned scratch
high-water mark. The workload supplies `spawn-bench.wasm` and `/bin/hello`
directly and uses an empty VFS, independently of the default-rootfs
`process-lifecycle` suite. Its ordinary spawn uses the fixed environment
`LANG=C`, `PATH=/bin`; the large cases use a deterministic 84,386-byte complete
wire blob. Every sample is accepted only after `waitpid` reports that the child
exited normally with status zero.

| Metric | Unit | What it measures |
|--------|------|------------------|
| `spawn_ms` | ms | One ordinary spawn plus successful child wait |
| `spawn_large_wire_bytes` | bytes | Complete deterministic large-spawn wire size asserted by both host wrappers |
| `spawn_large_first_ms` | ms | First spawn with an 84,386-byte complete wire blob |
| `spawn_large_repeat_ms` | ms | Mean of five subsequent 84,386-byte spawns in the same kernel |
| `spawn_scratch_kernel_bytes` | bytes | Kernel WebAssembly memory size after the workload |

For this workload, post-run kernel memory is also peak kernel memory only
because WebAssembly memory grows monotonically and cannot shrink. The kernel
reads each spawn request straight from the caller's memory (ABI 51), so there
is no retained spawn scratch to report. These are properties of the measured implementation, not a general
claim that a final sample can substitute for peak-memory instrumentation.

#### go-runtime

Measures the syscalls the Go runtime makes itself, without libc, and the
scheduling, locking and collection that depend on them. The other suites run C
programs, so none of them reaches this code. The program uses an empty VFS and
writes only to `/tmp`. Build it with the Go toolchain described in
[go.md](go.md); for a before/after comparison, build each side with its own
toolchain, because the measured code is in the Go runtime:

```bash
export KANDELO_GO_ROOT="$PWD/.scratch/go-sdk/go"
scripts/dev-shell.sh benchmarks/go-bench/build.sh
```

| Metric | Unit | What it measures |
|--------|------|------------------|
| `go_start_ms` | ms | Kernel start plus a Go program that exits at once |
| `go_time_now_us` | microseconds | `time.Now()`, which reads two clocks |
| `go_fstat_us` | microseconds | `File.Stat()` on a tmpfs file |
| `go_stat_path_us` | microseconds | `os.Stat()` on the same file |
| `go_write_4k_us`, `go_read_4k_us` | microseconds | One 4 KiB `pwrite`/`pread` on that file |
| `go_usleep_20us_us`, `go_usleep_1000us_us` | microseconds | How long the runtime's internal `usleep` of 20 µs or 1 ms takes |
| `go_time_sleep_1ms_us` | microseconds | How long `time.Sleep(time.Millisecond)` takes |
| `go_chan_round_trip_us` | microseconds | Channel round trip between two goroutines on one thread |
| `go_pipe_round_trip_us` | microseconds | One-byte pipe round trip between two goroutines |
| `go_mutex_contended_ms` | ms | Four goroutines contending for a mutex on two threads |
| `go_gc_ms` | ms | `runtime.GC()` with 50,000 live objects, on two threads |

#### wordpress

Runs PHP 8.4 with a full WordPress 6.7 installation. Two measurements: cold CLI load time and HTTP server first-response time.

| Metric | Unit | What it measures |
|--------|------|------------------|
| `cli_require_ms` | ms | `php -r "require 'wp-load.php'"` — process start to exit |
| `http_first_response_ms` | ms | Start PHP built-in server, time to first HTTP response |

Each suite round first copies the WordPress tree and the router script into a
fresh scratch directory under the OS temp directory, following symlinks (see
[Checkout location](#checkout-location-does-not-change-the-numbers)). The
measurements run against that copy; the checkout's tree is only the source.
Each Node measurement starts from the WordPress setup state: the benchmark
removes and recreates `wp-content/database`, removes `wp-content/debug.log`, and
does the same cleanup after the measurement. When the OPcache side module is
available and `NO_OPCACHE` is not `1`, the measurement uses
`opcache.file_cache_only=1` with timestamp validation disabled. Each suite
round creates a private cache root inside its scratch copy, and the CLI and
HTTP measurements each receive a separate empty cache directory that is reset
before and after timing. The scratch copy is removed when the round finishes,
so compiled scripts cannot carry across metrics, rounds, concurrent benchmark
processes, or worktrees. The HTTP measurement fails if the first response
carries a PHP warning or fatal error, rather than timing an error page.

**Prerequisites:**

| Component | Path | Build command |
|-----------|------|---------------|
| PHP CLI | `packages/registry/php/php-src/sapi/cli/php` | `scripts/dev-shell.sh bash packages/registry/php/build-php.sh` |
| WordPress | `packages/registry/wordpress/wordpress/wp-settings.php` | See below |
| Router script | `packages/registry/wordpress/demo/router.php` | (included in repo) |

Build requirements: `wasm32posix-cc` SDK. The PHP build script automatically builds dependencies (SQLite, zlib, OpenSSL, libxml2). WordPress must be downloaded separately into `packages/registry/wordpress/wordpress/`.

#### mariadb

Runs MariaDB 10.5 with the Aria or InnoDB storage engine. Measures bootstrap (system table creation) and a sequence of SQL operations.

Four suite variants are registered so wasm32 and wasm64 builds can be compared side-by-side in one `run.ts` invocation:

| Suite | Engine | Wasm ABI | Install dir |
|-------|--------|----------|-------------|
| `mariadb-aria`     | Aria   | wasm32 (ILP32) | `mariadb-install/` |
| `mariadb-aria-64`  | Aria   | wasm64 (LP64)  | `mariadb-install-64/` |
| `mariadb-innodb`   | InnoDB | wasm32 (ILP32) | `mariadb-install/` |
| `mariadb-innodb-64`| InnoDB | wasm64 (LP64)  | `mariadb-install-64/` |

| Metric | Unit | What it measures |
|--------|------|------------------|
| `bootstrap_ms` | ms | System table initialization (`--bootstrap` mode) |
| `query_create_ms` | ms | CREATE TABLE (2 tables) |
| `query_insert_ms` | ms | Batch INSERT (100 rows into each table) |
| `query_select_ms` | ms | SELECT with WHERE clause |
| `query_join_ms` | ms | JOIN across two tables |

Set `MARIADB_BENCH_VERBOSE=1` to forward mariadbd stdout/stderr to the shell (useful for debugging hangs or slow bootstraps).

Each query metric times one `mysqltest` session: process start, connect, the
SQL, and exit. `mariadbd`, `mysqltest`, and the bootstrap SQL are resolved and
read once before any timing. Resolving a program runs the binary resolver, which
checks the program index (about 0.9 s, growing with the number of packages); it
used to run inside every timed query and made up about 90% of each query number.
The data directory is a fresh scratch directory under the OS temp directory,
removed after the run.

**Prerequisites:**

| Component | Path | Build command |
|-----------|------|---------------|
| MariaDB server (wasm32) | `packages/registry/mariadb/mariadb-install/bin/mariadbd.wasm` | `scripts/dev-shell.sh bash packages/registry/mariadb/build-mariadb.sh` |
| MariaDB server (wasm64) | `packages/registry/mariadb/mariadb-install-64/bin/mariadbd.wasm` | `scripts/dev-shell.sh bash packages/registry/mariadb/build-mariadb.sh --wasm64` |
| mysqltest client        | `<install-dir>/bin/mysqltest.wasm` | (built by same script) |
| System table SQL        | `<install-dir>/share/mysql/mysql_system_tables*.sql` | (built by same script) |

Build requirements: `cmake` and the `wasm32posix-cc` / `wasm64posix-cc` SDK
supplied through the declared development shell. The build is a two-phase
cross-compilation (host build for code generators, then wasm cross-compile).
The wasm64 build uses `-O1` instead of `-O2` because of a suspected, unverified
LLVM wasm64 backend miscompilation in table-lookup sign-extension, observed
on LLVM 21 and not yet re-tested on the pinned LLVM 23.1.3 (no
standalone reduction yet; see the registry entry
[`LLVM-WASM64-O2-TABLE-SIGNEXT-MISCOMPILE`](../tests/runtime-workarounds/LLVM-WASM64-O2-TABLE-SIGNEXT-MISCOMPILE/entry.md)).
A missing declared tool is a
reported environment block, not permission to use an undeclared host binary.

#### Checkout location does not change the numbers

On Node the application suites run guest programs directly on the host
filesystem, so the paths a guest touches are real host paths, and work that
walks or mirrors a path grows with the checkout's depth on disk. PHP's opcache
file cache, for example, recreates each script's absolute path inside the cache
one directory at a time: a checkout one directory deeper cost WordPress about
560 extra `mkdir` calls per run. The WordPress and MariaDB suites therefore stage
their path-sensitive data under the OS temp directory, which has the same path
for every checkout in one environment. Run before/after comparisons in the same
environment (for example, both under `scripts/dev-shell.sh`, which sets its own
`TMPDIR`).

### Building All Suite Prerequisites

Follow the [prerequisites](#prerequisites) in each comparison checkout. For
both hosts, prepare the unpacked WordPress tree for Node and the verified
application images for the browser.

### Running the Complete Suite for Performance Work

When measuring the performance impact of kernel changes, **run every enabled
suite on both hosts**. Application-level suites (WordPress and the MariaDB
variants) exercise different syscall patterns and threading models that
micro-benchmarks miss.

```bash
# Full comparison workflow:
# 1. Run baseline on both hosts
scripts/dev-shell.sh npx tsx benchmarks/run.ts --rounds=3
scripts/dev-shell.sh npx tsx benchmarks/run.ts --host=browser --rounds=3

# 2. Apply changes

# 3. Run again on both hosts
scripts/dev-shell.sh npx tsx benchmarks/run.ts --rounds=3
scripts/dev-shell.sh npx tsx benchmarks/run.ts --host=browser --rounds=3

# 4. Compare
scripts/dev-shell.sh npx tsx benchmarks/compare.ts benchmarks/results/<before>.json benchmarks/results/<after>.json
```

When a required binary is missing, the runner prints the artifact report and
fails before starting workloads. Build the missing prerequisites (see above)
before drawing conclusions about performance impact.

### Comparing Results

Use the comparison tool to diff two benchmark runs:

```bash
scripts/dev-shell.sh npx tsx benchmarks/compare.ts benchmarks/results/before.json benchmarks/results/after.json
```

Output is a markdown table with percentage change for each metric. Regressions (>5% worse) are bolded:

```
| Benchmark                      | Before | After | Change  |
|--------------------------------|--------|-------|---------|
| syscall-io/pipe_mbps           | 245.5  | 260.1 | +5.9%   |
| syscall-io/syscall_latency_us  | 12.3   | 15.1  | **+22.8%** |
| process-lifecycle/fork_ms      | 45.2   | 44.8  | -0.9%   |
```

For throughput metrics (`*_mbps`, `messages_per_sec`), a decrease is a regression. For latency/duration metrics, an increase is a regression.

### Writing a Custom Suite

Create a TypeScript file in `benchmarks/suites/` that exports a `BenchmarkSuite`:

```typescript
import type { BenchmarkSuite } from "../types.js";

const suite: BenchmarkSuite = {
  name: "my-suite",
  async run(): Promise<Record<string, number>> {
    // Run workload, return metric_name → value
    return { ops_per_sec: 1234.5 };
  },
};

export default suite;
```

Register it in `benchmarks/run.ts` by adding an entry to `SUITE_MODULES`:

```typescript
const SUITE_MODULES: Record<string, string> = {
  // ...existing suites...
  "my-suite": "./suites/my-suite.js",
};
```

Benchmark programs live in `benchmarks/programs/` (C) and `benchmarks/go-bench/` (Go) and output metrics as `key=value` lines on stdout, which suites parse with a simple regex.


## Native visible-frame observer controls

Before measuring desktop input-to-display, run the [native observer controls](../benchmarks/desktop-latency/README.md).
They exercise DOM and worker WebGL2 color changes on Chromium, Firefox and
WebKit, using an owned-window macOS WindowServer stream and bounded clock
conversion. A deliberately delayed input and a no-op input check that the
observer neither hides dispatch delay nor invents a response. A locked or
suspended display invalidates the run.

These controls do not measure Kandelo desktop latency or instrumentation
overhead. Keep their evidence separate from application workloads. For the
latter, correlate the actual visible cursor or content with its triggering
input, retain unmatched/coalesced observations, identify the display cadence
and compare instrumentation on and off. A rAF callback or unrelated later
KMS commit is insufficient evidence of visibility.
