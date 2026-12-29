# libuv loop backend

Revision 13 adds opt-in 64-bit filesystem timestamps through
`uv_kandelo_fs_stat64`, `uv_kandelo_fs_lstat64`, `uv_kandelo_fs_fstat64`,
and `uv_kandelo_fs_poll_start64`. The original stat and polling APIs keep
their layouts and symbols. The new stat requests return `uv_kandelo_stat64_t`
through `uv_fs_get_ptr`. Release the result with `uv_fs_req_cleanup`.
Polling callbacks can read the wide results for the duration of the callback.

Revision 10 teaches `uv_resident_set_memory` to read the calling process's
`/proc/self/status` `VmRSS` line and return that count in bytes. Ordinary Wasm
has no page table of guest frames. The kernel writes `VmRSS: 0 kB` for a live
ordinary process, and this function returns success 0. That zero is not the
linear reservation. The literal `unavailable` still returns `UV_ENOSYS`
without writing, so an old status file fails closed. A
grouped process reports `N kB`; the function writes `N * 1024`, including a
zombie's real `0 kB`. `EAGAIN` and `EIO` from the status file stay `UV_EAGAIN`
and `UV_EIO` and do not write. A missing, truncated, or malformed line is
`UV_EIO`. A null pointer is `UV_EINVAL`. Peak RSS stays on `uv_getrusage`,
which still returns `UV_ENOSYS` without writing. Total and free physical
memory stay unknown. This source change is not a qualified runtime result.

Revision 9 includes musl's `sys/sysinfo.h` in the portable CPU/load source
partition. The unchanged upstream load-average fallback needs its structure
and function declarations. The shared OS now returns `ENOSYS` when accounting
is unavailable; the library preserves the original failure path rather than
inventing measurements. This fixes the revision-8 compilation failure;
current runtime qualification remains pending.

This initial wasm32 library builds the exact libuv 1.52.1 sources in the
verified Node.js 26.13.0 archive through upstream CMake and Kandelo's normal
SDK/resolver/cache. The SpiderMonkey embedding's native Node timer backend
uses this library for its loop and timer/check/idle handles. Wider Node I/O
integration remains incomplete; see the upstream runtime evidence ledger.

The standalone libuv 1.52.1 release differs from Node's copy in
src/unix/fs.c, src/uv-common.c, src/win/fs-event.c and src/win/tcp.c.
The recipe therefore selects deps/uv from the pinned Node archive, keeping
its existing patch set. The added patch selects upstream posix-poll.c and
posix-hrtime.c for CMAKE_SYSTEM_NAME=Kandelo. It never defines __linux__.

Revision 4 makes the installed static pkg-config paths relative to the pkg-config
file. The revision 3 and revision 4 runtime archives are byte-identical; relocated
CMake and pkg-config tracing consumers pass on Node. See
the package-owned test sources.

Consumers must use the installed CMake target libuv::uv_a or
pkg-config --cflags --libs libuv-static. Both supply
UV_PLATFORM_KANDELO=1, which selects the matching public uv_loop_t layout.
Omitting it creates an incompatible layout; it is a required compile flag.
The explicit Kandelo selector takes precedence over ambient legacy OS macros
in embedding translation units. The library itself builds as Kandelo without
Linux identity flags.

The thread-entry patch replaces upstream's incompatible function-pointer
cast with a real pointer-returning pthread wrapper. A successful creation
transfers the allocated callback/argument pair to the child, which copies
and frees it before calling the original void callback. Creation failure
frees the pair in the caller. This is a C callback-signature portability
fix, not an engine or kernel workaround.

The Kandelo filesystem event backend opens the optional guest device
`/dev/kandelo/fs-events`. It binds a readable target descriptor and consumes
kernel events through the portable poll backend. Without the device,
`uv_fs_event_init` returns `UV_ENOSYS`. Recursive watching through this
libuv backend returns `UV_ENOTSUP`. A stopped watcher releases its device,
target descriptor and poll registration. The package control checks for
the device independently and exercises the corresponding contract.

Process titles use upstream `src/unix/proctitle.c` (patch 0011):
`uv_setup_args` copies the arguments, and `uv_set_process_title` writes the
title into that storage, so it can be no longer than the original arguments.
`src/kandelo-proctitle.c` publishes each title with `prctl(PR_SET_NAME)`, as
upstream's Linux backend does, so `/proc/<pid>/comm` shows its first 15
bytes. `/proc/<pid>/cmdline` keeps the arguments the process started with:
the kernel does not read the program's argument memory again, so `ps -o args`
does not show the new title.

Revision 5 also selects the complete unchanged upstream `procfs-exepath.c`.
`uv_exepath` reads the guest kernel's actual `/proc/self/exe`, including its
executed-image identity independently of `argv[0]`; it keeps upstream buffer
validation, truncation and termination behavior. This requires no kernel change.
See the package-owned test sources
for current identified-artifact evidence, separate from the earlier loop receipt.

Revision 6 adds the Kandelo memory API boundary. It is source work pending the
joint startup batch build and runtime validation. `uv_get_constrained_memory`
uses the complete upstream resource-limit helper and the guest's actual
`RLIMIT_AS` and `RLIMIT_DATA`; changes to those limits are queried on each call.
Those allocation constraints do not measure physical free or resident memory.
The guest currently exposes no genuine physical-memory capacity/free service,
so `uv_get_total_memory` and `uv_get_free_memory` return libuv's documented
unknown value, zero. `uv_get_available_memory` follows the free-memory result.
Revision 6's `uv_resident_set_memory` returned `UV_ENOSYS` without changing its
output. Revision 10 is the current reader. A null output pointer returns
`UV_EINVAL`. Node's RSS and `memoryUsage` functions still take the error path
when the status line cannot supply a byte count, rather than receive a
fabricated measurement.
`uv_getrusage` forwards process queries to the guest kernel, which currently
returns `UV_ENOSYS` without writing the output. `uv_getrusage_thread` returns
`UV_ENOSYS` because Kandelo lacks a thread accounting selector. Both functions
return `UV_EINVAL` for a null output pointer. Mapped ranges and file-cache pages
do not provide CPU time or residency measurements.
See the [libuv memory contract](https://github.com/libuv/libuv/blob/v1.52.1/docs/src/misc.rst)
and the startup batch's source/runtime evidence distinction.

`uv_random()` reads POSIX `getentropy()`, which needs no file descriptor, as it does on macOS and OpenBSD; Linux and FreeBSD use `getrandom()`. Upstream libuv picks its source by operating-system name and reads `/dev/urandom` on systems it does not know, so a process that had used up its descriptors could not seed V8 and Node aborted.

Kandelo uses libuv’s POSIX timestamp conversions for path, symlink and open-descriptor updates. Path operations call `utimensat`; the symlink form passes `AT_SYMLINK_NOFOLLOW`. Descriptor operations use `futimens`. The separate `libuv-fs-timestamps` guest control checks fractional timestamps, dates beyond 2038, and the identity of renamed and unlinked open files on rootfs and tmpfs.

This is an initial event-loop backend, not complete libuv support. OS-specific
physical-memory/resource/CPU/network-interface reporting remains incomplete.
The revision-4 target-header AST and archive-symbol
inventory found 318 declared public functions and ten missing definitions.
Revision 5 supplied `uv_exepath`. The five memory declarations have definitions
staged in revision 6; source presence is not link or runtime evidence.
`uv_cpu_info`, `uv_interface_addresses`, `uv_loadavg` and `uv_uptime` still lack
definitions. The previous nine-missing-symbol inventory remains historical until
the joint batch rebuild repeats the target-header/archive comparison.
Symbol presence is not runtime conformance evidence. Process spawn,
signal behavior, socket operations, DNS, cancellation, fork recovery, OOM and
full teardown still need focused validation. No product image includes this
library, and it is not in the local-supported build set. No generated upstream
man pages are shipped; the pinned Node bundle omits libuv's Sphinx API sources,
which upstream publishes separately.

The next unbuilt link batch adds interface enumeration using the complete
upstream `bsd-ifaddrs.c`. Its address filtering, allocation and copying remain
upstream; a Kandelo branch obtains hardware addresses through `SIOCGIFHWADDR`
instead of BSD `AF_LINK` records. Both IP and hardware addresses come from the
existing shared libc/kernel interface table. Failures retire the whole output
allocation. No host or kernel interface is added.

That batch also implements `uv_uptime` through the guest's `CLOCK_BOOTTIME`,
propagating clock errors and retaining subsecond precision. The platform's
documented monotonic-equivalent boot-clock boundary still applies: this source
addition does not establish suspend accounting or a qualified guest boot epoch.
Neither addition has been built or runtime-qualified. CPU information and load
averages remain outstanding implementation work; the kernel's current constant
`sysinfo` records must not be treated as measured data.

The self-judging test/backend-controls.c uses real guest clocks, descriptors,
threads and files. Executable-path controls compare real procfs bytes, test
invalid/small/exact buffers, and execute a real copy of the guest image under a
new VFS name with an unrelated `argv[0]`. Its CMake consumer checks public ABI layouts and exercises
empty loops, timers/ref/close, prepare/check phases, cross-thread async wakeups,
thread-pool work, pipe polling and async filesystem effects, plus explicit
unsupported boundaries. Results and artifact identities belong in the upstream
Node evidence ledger; this source alone is not proof that any host passes.
The memory controls check unavailable physical memory, an RSS result that
follows the calling process's `VmRSS` line without overwriting the sentinel
when that line is `unavailable`, and real constraint changes through guest
`getrlimit`/`setrlimit`. The Node-host run of revision 10 passed 19 cases and
0 failures, including `physical-memory-unknown-and-rss-follows-proc-status`.
The guest program was `accef9d7b310ecf1689dad3be4464049cf87d3a1f3ba9425bd88885a90603fbf`
(269169 bytes) and the kernel was `a31aba6b210a5849e17dd3db54656abdcfd9e9f261d6169c3e4c81b5f11e05d2`
(3759278 bytes). That run is an empty guest filesystem, not installed Node.
The browser projects have not been rerun for revision 10.

## Focused checks

Run these from the repository root. The build script resolves the declared
library, builds a static guest executable, and applies the normal fork
instrumenter. These checks use an empty guest filesystem, not a partial or
canonical product image. The browser fixture explicitly disables canonical
/etc seeding and historical ABI-fixture provisioning; it retains the real
BrowserComputer, workers, syscalls and image writer.

```bash
scripts/dev-shell.sh bash packages/registry/libuv/test/build-controls.sh "$PWD/.scratch/libuv-controls"
scripts/dev-shell.sh node_modules/.bin/tsx packages/registry/libuv/test/run-controls.ts \
  .scratch/libuv-controls/libuv-backend-controls.wasm .context/libuv-node-controls.json
scripts/dev-shell.sh bash -c '
  export KANDELO_LIBUV_CONTROLS_WASM="$PWD/.scratch/libuv-controls/libuv-backend-controls.wasm"
  apps/browser-demos/node_modules/.bin/playwright test \
    --config packages/registry/libuv/test/browser/playwright.config.ts \
    --project chromium --project firefox --project webkit
'
```

The browser runner needs the normal image-builder helpers. If absent, build
them with `scripts/dev-shell.sh bash crates/kandelo-image-module/build-wasm.sh`.
It does not need a canonical rootfs image. Current identified-artifact results,
failed attempts and limits are in
the package-owned test sources.

The next unbuilt batch compiles the complete upstream Linux source under guards
that select its portable CPU/load procfs readers only, alongside the existing
Kandelo loop. It does not define `__linux__` or add a second event loop. The CPU
reader's single allocation is paired with its original matching free policy.
The CPU reader finds one processor per `cpuN` line of `/proc/stat` and its
model in `/proc/cpuinfo`, which says "unknown" because the host reports none;
the speed is 0. The load reader
uses `/proc/loadavg` and preserves the upstream leave-output-unchanged behavior
when no measurement can be obtained. The simulated `sysinfo` fallback is not a
measurement source. An unchanged, initially zero Node load-average buffer does
not prove a measured idle machine. The kernel divides the machine's CPU time
evenly among its processors, because the host does not say which one ran a
thread. This defines real queries and their failure paths; it does
not qualify statistics, startup, or module conformance.
