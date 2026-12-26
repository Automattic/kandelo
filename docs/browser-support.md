# Browser Support

> **Contributor note — dual-host parity is load-bearing.** The browser host is a peer of the Node.js host, not a follower. Any change touching host-runtime behavior MUST land symmetrically on both hosts, **in the same PR**, unless a documented platform boundary explains the difference. See [`CLAUDE.md`](../CLAUDE.md#host-runtime-contract) for the requirements.

## Overview

**More → Help** opens a short README-style introduction to Kandelo, including
getting started, file import/export, storage basics, and links to the user
guide and community. The same dialog is available from initial setup and
setup errors, without a running guest. Its copy lives in `HelpDialog.tsx`.

**More → Export → Export files…** downloads the running computer's files as a ZIP,
optionally limited to a selected folder. The browser UI uses
`KernelHost.captureVfsReader()` for directory metadata and bounded range
reads through the existing kernel-worker APIs. The reader is pinned to an
attachment generation and fails if the computer is detached or replaced,
including while a read is pending. Only copied bytes reach the UI, without
guest `WebAssembly.Memory` objects or shared VFS buffers.
ZIP generation writes sequentially with backpressure to a browser save
picker, or buffers up to 256 MB for a normal download. Cancellation aborts
the writer; read failures fail the archive. The live traversal does not freeze
the guest or produce a bootable image. See the [user guide](../docs-site/guide/moving-files.md#download-files-as-a-zip)
for exclusions, metadata, and ZIP limits. Node uses the same captured reader;
the download controls are browser-only.

New computers default to **Added and changed files**, which compares the live
tree with a separately opened reference image through `KernelHost.referenceFiles`.
The reference reader uses the normal `BrowserKernel` directory/range-read
surface, including lazy resource resolution, without starting guest apps or
attaching persistence. Its worker is retired before its staged source is
removed. The comparison streams bytes rather than retaining entire files;
unchanged directories are omitted unless needed to contain changed entries.
**All files** does not open a reference reader. File contents, mode, uid/gid,
entry types, and link targets are compared; timestamps are not.

`StoredComputer.referenceImageIdentity` pins the initial source identity in
`computer.json`: `vfs-sha256:` for decoded positioned sources or
`download-sha256:` for byte-backed downloads. Restored computers retain that
identity rather than adopting the current template. Legacy computers without
it retain full export but disable comparison. These are optional app metadata
and session-reader additions, with no filesystem format or guest ABI change.

Kandelo uses SharedArrayBuffer, workers, `Atomics.waitAsync`, and WebAssembly
features whose availability varies by browser engine and guest architecture.
SharedArrayBuffer support alone does not establish support for a browser
version. The engine-specific validation and limitations below distinguish
wasm32, wasm64, and host capabilities. The shared-kernel architecture uses
one kernel Wasm instance in a dedicated worker, with each process running in
a sub-worker.

## Required HTTP Headers

SharedArrayBuffer requires a secure context (HTTPS, or a trustworthy local
address such as `127.0.0.1`) and cross-origin isolation:

```
Cross-Origin-Opener-Policy: same-origin
Cross-Origin-Embedder-Policy: require-corp
```

Without cross-origin isolation, `SharedArrayBuffer` is unavailable and the
kernel cannot initialize. The Vite development server sends these headers.
Production builds include an isolation service worker for hosts that cannot
set them directly; its first activation may require a reload. An insecure
remote HTTP origin cannot be repaired by that service worker. See
[Directory-scoped production hosting](#directory-scoped-production-hosting).

## Service worker and storage setup failures

Before boot, Kandelo must register its service worker and store data for the
page's origin. When either fails, the app names the cause it can verify and
shows the browser's original error under **Technical details**. A failure
that has nothing to do with the service worker or storage keeps its own
message; if storage also refuses writes, the storage report appears below it.

A browser's registration rejection rarely names its cause. Firefox 162
rejects with "encountered an error during installation" both when the
origin's storage group is full and when the script answers HTTP 404, so the
diagnosis never interprets that text. It gathers independent evidence
(`web-libs/kandelo-session/src/browser-setup-diagnosis.ts`):

| Failure | What the page detects | How it is reported |
|---|---|---|
| Insecure origin (for example a LAN address over HTTP) | `window.isSecureContext` is false | Confirmed |
| Service workers turned off (private window, setting, policy or extension) | `navigator.serviceWorker` is missing on a secure page; which of these did it is not detectable | Confirmed that the API is missing; the reason is not claimed |
| Script fetch failure | The page fetches the script itself: network error, non-2xx status or non-JavaScript type | Confirmed |
| Site data blocked | Opening IndexedDB throws `SecurityError` | Confirmed |
| Storage full | A 1 MiB incompressible IndexedDB write is refused with `QuotaExceededError` | Likely, when only the probe failed; confirmed when the failure itself was a quota error |
| Storage not working (for example damaged site data) | The write probe fails with an error other than `SecurityError` or `QuotaExceededError`, such as `UnknownError` | Likely; the screens say Kandelo cannot repair it and that clearing site data removes every saved computer |
| Origin private file system refused | `navigator.storage.getDirectory()` fails (WebKit's ephemeral storage, which Safari uses for private windows, does this) | Confirmed that it is refused; whether this is a private window is not claimed |
| Cross-origin isolation still off | `window.crossOriginIsolated` is false after Kandelo's worker took control and the page reloaded; the page also reports whether it runs in a frame | Likely; a framed page is told to open in its own tab, otherwise the reason (extension, security software, browser setting) is not claimed |
| Worker too slow to take control | Setup stopped waiting while Kandelo's worker was still installing, waiting or activating, or was active without controlling the page | Confirmed, with the state the worker was in |
| Nearly full | This origin's reported usage is at least 90% of its reported quota | Likely |

Anything else is reported as an unknown cause, with every check's result.

Two cases recover without a screen. When another script (an older
deployment, or another app on the same address) is registered at Kandelo's
scope, `register()` returns while that worker is still active and Kandelo's
is installing; setup waits for Kandelo's worker to take over instead of
failing. A forced reload (Shift+Reload) loads the page without any worker,
and an already active worker does not claim pages again by itself, so setup
asks it to (`claim-clients`). The first case was observed in Chromium 160,
Firefox 162 and WebKit 27.2. The forced reload was observed in Chromium
only; Playwright cannot force one in Firefox or WebKit.

**Storage grouping differs by engine.** Firefox's quota manager groups
origins by site: every port and scheme of an IP address such as `127.0.0.1`
shares one limit, and a domain shares it with its other subdomains.
Chromium and WebKit give each origin (scheme, host and port) its own quota.
In Firefox, `navigator.storage.estimate()` reports the group's limit but
only this origin's usage, so an origin whose sibling ports filled the group
can report 0 bytes used. The write probe, not the estimate, detects a full
group. A full Firefox group stops a new service worker from installing.
Chromium still installs one into a full origin, but OPFS, Cache Storage and
IndexedDB writes fail. These observations come from Firefox 162, Chromium
160 and WebKit 27.2 under Playwright, with Firefox constrained by
`dom.quotaManager.temporaryStorage.fixedLimit` and Chromium by the DevTools
`Storage.overrideQuotaForOrigin` command. The DevTools override does not
change the quota that `estimate()` reports.

**Preflight.** On a page that Kandelo's service worker does not yet control,
the app runs the write probe before boot, because the browser is about to
store the worker's script. A controlled page reads only the estimate, so
ordinary loads write no probe. A refused write, blocked storage, or usage at
or above 90% of the quota shows a warning first; the visitor can free space
or choose **Start Kandelo anyway**.

**Freeing space.** The warning and failure screens list this origin's saved
computers (through the computer library, which refuses to delete a computer
open in another tab), cached lazy downloads, unfinished image exports and
experimental persistent storage, with sizes
(`web-libs/kandelo-session/src/browser-storage-inventory.ts`). Each deletion
needs an explicit confirmation that names what will be lost; experimental
persistent storage is listed but not deletable here. Another origin's data,
including a sibling port in Firefox's group, is visible only from that
origin or the browser's site data settings, which the screens explain. For
loopback development addresses, the screens link the other loopback
hostname (`localhost` for `127.0.0.1`, and the reverse); it has separate,
initially empty storage.

Playwright cannot lower WebKit's quota, so the WebKit test covers the
refused origin private file system instead of a full quota
(`apps/browser-demos/test/storage-setup-failure.spec.ts`).

## Architecture

The kernel runs in a dedicated web worker, freeing the main thread for UI rendering and coordination only. The main thread uses `BrowserKernel` as a thin proxy that communicates with the kernel worker via `postMessage`.

```
Main Thread (BrowserKernel)              Kernel Worker
├── UI / rendering                       ├── CentralizedKernelWorker
├── Page API (boot, stdin, network)      ├── Boot image bytes (the kernel owns /)
├── PTY terminal ──pty events──>         ├── Kernel Wasm instance
├── HTTP bridge / TCP injection          ├── Syscall dispatch (Atomics.waitAsync)
├── Local virtual network                ├── POSIX socket routing
├── App clients (MySQL, Redis)           ├── Process lifecycle (fork/exec/clone/exit)
│   └── async pipe ops ────────────────> ├── Process sub-worker creation
│                                        ├── Connection pump (HTTP↔TCP bridge)
│                                        ├── Exec reads binaries from VFS
└──── MessagePort (RPC) ───────────────> └── Blocking retry management
                                                    │
Service Worker ──MessagePort──> Kernel Worker       │
                                                    │
                                   Process Workers ──┘ (SharedArrayBuffer channels)
```

| Component | Location | Purpose |
|-----------|----------|---------|
| `BrowserKernel` | `host/src/browser-kernel-host.ts` | Main-thread proxy that sends messages to the browser kernel worker |
| Browser kernel worker entry | `host/src/browser-kernel-worker-entry.ts` | Hosts CentralizedKernelWorker and owns process lifecycle |
| `CentralizedKernelWorker` | Kernel worker | Kernel instance, handles all syscalls |
| Worker supervisor | `host/src/worker-supervisor.ts`, started from the process worker entry | Sibling of the kernel worker that owns every process and thread Worker ([in-thread kernel](in-thread-kernel.md#the-worker-supervisor)) |
| Process Workers | Sub-workers of the Worker supervisor | One per process, communicates via SharedArrayBuffer + Atomics |
| Service Worker | `apps/browser-demos/public/service-worker.js` | Intercepts HTTP for nginx/WordPress demos |
| Connection pump | `host/src/browser-kernel-worker-entry.ts` | Bridges HTTP requests to kernel TCP pipes |

Worker bundles must keep their entry modules terminal: inline dynamic imports,
remove unused generated entry exports, and reject a chunk that imports a
stripped entry. Playwright WebKit 26.6 re-evaluates a module Worker entry when
its dynamic dependency imports a helper back from that entry, replacing an
initialized message handler with fresh state. A standalone reproduction and
Chromium/Firefox controls are recorded in
[WebKit terminal Worker entry workaround](../tests/runtime-workarounds/WEBKIT-WORKER-ENTRY-EXPORTS/entry.md).
Native Safari has not been checked for this reproduction.

### Key Design Decisions

- **Kernel in dedicated worker**. Browser syscall notification uses `Atomics.waitAsync`. The browser schedules each channel relisten through its MessageChannel-backed `setImmediate` queue. A syscall that is already pending runs in that task. A pending syscall observed at registration or after a native wait schedules a dispatch task so Worker messages and timers can run. Node.js keeps its default batching. The immediate queue yields after
  four milliseconds of continuous work through `scheduler.yield()` where
  available, otherwise through the timer queue. A rejected scheduler yield
  also falls back to a timer. This keeps device clocks, blocked
  syscall retries, and lifecycle timers progressing on WebKit, where an
  uninterrupted MessageChannel chain can starve timers.
- **Process-memory construction**: the current source candidate uses canonical
  allocator-owned native construction on Node and all browser engines. Ordinary
  fork completes admission and copying into its independent child memory before
  the first asynchronous yield. Creator admission still covers publication and
  rollback, and shutdown closes that admission before draining existing creators.
  Public checkpoint 1.32 retains the earlier disposable-worker construction.
  Controlled WebKit tests reproduce reservation refusal in that path without
  OPFS; reducing ceilings delays rather than fixes it. A private control using
  canonical construction passes both real WordPress/MariaDB mixed workloads.
  The rebuilt candidate passes all six three-engine editor/recovery cases and
  all six mixed workloads, plus both WebKit constrained-profile workloads.
  Six two-ceiling churn cases complete 600 fork/exec cycles across the three
  engines. These are scoped results, not complete release acceptance. Native
  construction can pause the owning worker; no host timer can preempt that
  call. Whole-worker termination is containment, not proof of a completed
  persistence shutdown. The experimental disposable allocation utility remains
  available internally but is not the kernel runtime's default. The previous
  exhaustion-triggered synchronous owner fallback is not restored.
  Native constructor `RangeError` failures become the allocator's `ENOMEM`
  resource error on both synchronous and asynchronous paths, preserving the
  cause and releasing failed pending credits rather than misreporting exec
  allocation failure as filesystem `EIO`. This does not recover native
  reservations. The [construction controls](measurements/2026-10-23-webkit-memory-construction.md)
  record the WebKit application-pressure boundary and private control; they do
  not establish release acceptance of the new source candidate.
- **The kernel owns the filesystem** (`kernel.boot()`): the page hands `BrowserKernel` a pre-built VFS image, the main thread zstd-decodes it and transfers the bytes to the kernel worker, and the kernel parses it and serves `/` itself (`docs/architecture.md`, "Filesystem"); the scratch mounts and `/dev/shm` are an in-kernel tmpfs. The worker then exec()s `argv[0]` as the first user process. The main thread holds no filesystem and is not in the FS hot path. Service-supervised demos run dinit under the first kernel-allocated user PID (100); PID 1 remains the kernel's synthetic init reservation. Single-program demos exec the language interpreter directly.
  Browser harnesses that must stage a transient file between process spawns use
  `BrowserKernel`'s worker RPC methods (`readFileSnapshotFromVfs`,
  `writeFileToVfs`, `prepareVfsDirectory`, and `unlinkFileFromVfs`). The owning
  worker performs those through kernel exports (`kernel_rootfs_read_file`,
  `kernel_rootfs_write_file`, `kernel_rootfs_prepare_directory`,
  `kernel_rootfs_unlink_file`), so live guests see the change and the main
  thread never touches filesystem state. On both hosts, `writeFileToVfs` also
  asks Rust to sync rootfs persistence after the final positioned chunk and
  before acknowledging success. A journal or storage-flush failure rejects the
  write; an acknowledged install does not leave its last cached blocks behind
  on page refresh. This is not transactional file replacement: interruption
  before acknowledgment can leave a partial file. Ordinary guest `write` and
  `close` keep their POSIX writeback semantics; guests needing a durability
  boundary still use `fsync`, `fdatasync`, or `sync`.
  Reads follow the same rule. `readFileFromVfs`, `readDirFromVfs` and
  `statVfsPath` ask the worker (both `BrowserKernel` and `NodeKernelHost`
  implement them), and they are the only way `LiveKernelHost.readFile`,
  `readDir`, `stat` and the process list's uid-to-name lookup reach the
  filesystem. There is no synchronous filesystem handle on the kernel object
  for UI code to fall back to; a kernel without these methods makes the call
  fail with an error naming the missing method. A missing path resolves
  `null` from the worker and surfaces as `ENOENT`, not as empty bytes or an
  empty listing. The process list comes from `enumProcs`; directory and
  metadata inspection also expose live `/proc` and `/dev` entries.
  Files, directory snapshots and path metadata come from native inspection
  exports, using the same component-wise namespace walker as guest syscalls.
  This follows links across rootfs, tmpfs and Node foreign mounts. Directory
  entries retain their own symlink type/target and current uid/gid; `stat`
  follows the final link. Inspection uses root credentials from the immutable
  reserved init record without creating a process or borrowing guest file
  descriptors. Directory metadata larger than a scratch lease is streamed
  inside one serialized kernel entry. This inspection API does not read
  generated procfs file contents; normal guest reads still do.
  `subscribeVfsChanges(prefix, cb)` reports native rootfs and scratch-storage
  changes on both hosts. It is disabled until a prefix is watched. Events
  invalidate current state after the kernel call ends, and a bounded queue
  refreshes watched directories on overflow. See `docs/webmcp.md` for limits.
  A quiescent machine can return durable root-image bytes through
  `BrowserKernel.exportRootfsImage()`. The worker rejects export while a guest
  process or teardown is live, serializes it against the same staging and lazy
  materialization RPCs, and returns the image the kernel writes of its live
  `/` (`kernel_rootfs_export_image`). Scratch mounts and `/dev/shm`
  are boot-local and are recreated when those bytes start another machine.
  `BrowserKernel.exportBootableImage(file)` stages a portable disk image in an
  empty OPFS file while processes stay alive. Kandelo names the download
  `.kandelo-disk` through **More → Export → Export disk image** and WebMCP's
  `kandelo_export_disk_image`.
- **Transient programs** (`kernel.spawn(programBytes, argv)`): pages that fetch binaries at runtime (test runners, REPLs that load arbitrary user code, benchmark suites) transfer each program's bytes to the worker; the Rust `ProcessTable` allocates the PID and the worker returns it. Top-level creation, guest fork/spawn, and thread clone all draw from that one authoritative task-ID sequence; no browser or host-side allocator exists. There is no main-thread filesystem option: the former `memfs:` constructor option is gone, and every machine boots from an image.
- **Exact module reflection**: each process worker binds a compiled module to
  the exact Wasm bytes that passed artifact admission. Import and export names,
  kinds, and declaration order come from Kandelo's binary contract parser.
  This keeps Node.js, Chromium, Firefox, and WebKit on one path; in particular,
  JavaScriptCore (Safari 27.2's framework) compiles a module that imports or
  exports an `anyref` or `exnref` table, as every fork artifact does, but its
  `WebAssembly.Module.imports()` and `exports()` throw for it
  ([JavaScriptCore reflection workaround](../tests/runtime-workarounds/JSC-MODULE-REFLECTION-GC-TABLES/entry.md)).
  Modules created by an external embedder without registered bytes retain the
  native reflection fallback.
- **Signal-wait engine matrix**: the real BrowserKernel worker path runs the
  wasm32 ppoll/pselect interruption matrix and wait4 unknown-option rejection
  on Chromium, Firefox, and WebKit. Chromium and Firefox also run its wasm64
  counterpart. That recorded signal-wait scope is not a current WebKit
  Memory64 capability limit: Playwright WebKit 26.6 validates Memory64 and
  passes the native memory64 fork-process cases described below. WebKit's
  memory64 signal-wait matrix remains a separate coverage gap. Browser injection waits
  on guest-published atomic gates in the real process memory, so acceptance
  does not depend on a fixed event-loop delay.
- **Native fork process matrix**: the native instrumenter runs the
  same SDK/libc fixtures on memory32 and memory64 through real BrowserKernel
  workers in Chromium 153, Firefox 155 and Playwright WebKit 26.6. The matrix
  checks direct/indirect and loop forks, stack carryovers, recursive children,
  signals, pthread entry and allocation-failure recovery. At ABI 53 integration
  commit `d2aaebe3a4`, all 57 checks passed:
  52 positive guest scenarios, three Memory64 probes and two explicit WebKit
  stack-boundary checks, with no skips. WebKit exhausts its native stack on
  this fixture's 4,096-call shape. The test requires the exact stack diagnostic
  and checks root allocation recovery first. A separate 256-call shape retains sixteen live
  128-bit values per activation, forcing another 64 KiB continuation allocation
  while fitting the engine stack. It checks later ENOMEM, parent usability,
  absence of phantom children, page reuse, recovery fork and carry-value
  preservation on every engine and pointer width. This is Playwright coverage,
  not a claim of native Safari testing or Codex execution.
- **Exec reads from filesystem**: Like a real OS, `exec()` reads binaries from the kernel's filesystem. Programs are baked into the VFS image at build time, or are lazy files the image names and the host fetches on first exec. Symlinks are used for multicall binaries (e.g., coreutils).
- **dinit for service supervision**: Multi-process demos (nginx, redis,
  mariadb, nginx-php, wordpress, lamp, mariadb-test) bake `/sbin/dinit` and
  per-service files under `/etc/dinit.d/` into the VFS image via
  `addDinitInit()` (`images/vfs/scripts/dinit-image-helpers.ts`). dinit is the
  first user process, not PID 1. It reaps its directly supervised children and
  handles `depends-on` ordering and bootstrap-then-daemon chains. Synthetic
  PID 1 has no wait loop, so Kandelo does not yet reap children reparented to
  it. Page code waits for service-ready via `onListenTcp` (port-bind)
  callbacks, then starts driving the demo over kernel-loopback TCP or the HTTP
  bridge. The corresponding Node demo commands resolve and authenticate the
  same VFS artifacts, apply only per-run configuration such as a listen port,
  and start image-owned dinit through `NodeKernelHost.spawnFromVfs()`.
- **Connection pump in kernel worker**: HTTP↔TCP bridge runs inside the kernel worker with synchronous pipe I/O (direct Wasm export calls). Service worker transfers a MessagePort to the kernel worker for HTTP request delivery.
- **App clients on main thread**: MySQL and Redis wire protocol clients stay on the main thread and use async pipe operations via the message protocol.
- **Rust-owned advisory locks**: the browser host does not hold advisory-lock
  records in a `SharedArrayBuffer` or inspect their ranges. The machine-wide
  Rust `ProcessTable` manager is authoritative. When a blocking `F_SETLKW`
  conflicts, the browser worker parks that syscall channel; a Rust advisory-lock
  wake event reschedules parked lock requests after unlock, conversion, close,
  or process teardown. `ENOLCK` completes immediately, and the short retry
  timer is only a scheduling safety net. Descriptors queued through
  `SCM_RIGHTS` retain their Rust `OfdId`, `FileId`, and backing reference, so
  sender close, successful receipt, discard, and receiver-allocation failure
  all use the same final-reference rule without host-side lock inspection.

### ABI 40 host-package migration

ABI 40 removes the kernel's `host_fcntl_lock` import and removes the public
`wasm-posix-host` exports `SharedLockTable` and `LockInfo`, along with
`WasmPosixKernel.registerSharedLockTable()`. This is an intentional breaking
host-package API change, not a deprecation shim. Embedders must stop importing,
constructing, registering, or crash-resetting a shared lock table. The guest
`fcntl`, OFD-lock, and `flock` APIs remain available; all lock state, ownership,
range operations, and the 4096-normalized-record policy now live in the kernel
Wasm.

The host `StatResult.dev` and `StatResult.ino` fields now accept
`number | bigint`, and Node-backed adapters return `bigint` so device and inode
identities cannot lose precision. Embedders that serialize these values or use
number-only arithmetic must handle `bigint` explicitly. The kernel marshalling
contract remains exact unsigned 64-bit values.

### Syscall Flow

```
Process Worker → SharedArrayBuffer channel → Atomics.notify
→ CentralizedKernelWorker.handleChannel() → kernel_handle_channel()
→ result written to channel → Atomics.notify → Process Worker resumes
```

### HTTP Request Flow (nginx/WordPress demos)

```
Browser fetch → Service Worker intercepts
→ MessagePort → BrowserKernel.fetchInKernel() → Kernel Worker
→ kernel_inject_connection() → pipe write (raw HTTP)
→ nginx (Wasm) accepts, processes → pipe read (response)
→ MessagePort → Service Worker → browser Response
```

Injected TCP pipes live in the kernel's global pipe table (`pid == 0` for
`kernel_pipe_*` host calls), so a listener inherited across fork can accept the
connection in any nginx worker. The standalone nginx image runs with
`master_process on` and `worker_processes 2`.

The machine activation also owns its HTTP readiness probe. Retiring or
halting that activation aborts its pending fetch and retry timer before its
HTTP bridge is taken offline. A replacement activation has an independent
signal, so late old results cannot change its preview state. Current HTTP
failures still retry under the same 90-second readiness and five-second
request budgets, then surface the real failure; cancellation does not turn
an unavailable current application into a successful preview.

AF_UNIX stream listeners use the same shared-queue ownership model. This is the
path used by pre-fork PHP-FPM workers: a connection is queued once and whichever
worker wins `accept()` materializes its own connected socket around the global
pipe pair.

## Capabilities

### Multi-Process
- `fork()` via `wasm-fork-instrument` snapshot/restore — child runs in new sub-worker with copied memory
- `exec()` reads program binary from the shared filesystem, replaces process
- `posix_spawn()` — non-forking child creation with file actions (addchdir, addfchdir, addclose, adddup2)
- Process groups, wait/waitpid, cross-process signals, pipes

### Threads
- `clone()` with `CLONE_VM|CLONE_THREAD` — shared Memory between parent and thread Workers
- Used by MariaDB (5 threads), Redis (3 background threads)

### Networking
- POSIX AF_INET TCP and UDP inside the kernel, including local loopback and virtual IPv4 machine-to-machine networking
- Partial AF_INET6 streams and datagrams for `::`/`::1`; loopback streams have a cross-process path, while datagrams remain process-local, and neither provides external or virtual-network IPv6
- IPv4 loopback unicast and multicast route between processes; IPv6 loopback and AF_UNIX datagrams remain process-local
- `LocalVirtualNetwork` gives Kandelo machines virtual IPv4 addresses on a shared link; in the browser, network sessions carry that link between computers over WebRTC (see [network sessions](#purpose-checked-browser-peer-connections))
- A page can use `BrowserKernel.serveHostTcp()` to accept its machine's guest TCP connections as Web streams. Each service is private to that machine. TCP connects to `192.0.2.1` require a service on the destination port. [Host TCP services](architecture.md#networking)
- Browser networking backends preserve valid decimal one-, two-, three-, and four-component IPv4 forms, reject malformed/overflowing numeric forms, enforce ASCII host-label syntax and DNS length limits, and synthesize IPv4 addresses only for acceptable hostnames; they do not provide AF_INET6 DNS/transport
- Service worker cookie jar for session persistence (WordPress)
- HTTPS response streaming applies backpressure when the guest stops reading.
  The TLS bridge keeps a bounded queue of unread records so a large response
  cannot accumulate in the socket adapter.
- nginx serves static files and proxies to PHP-FPM via loopback TCP

### Filesystem
- The in-kernel root filesystem and tmpfs hold `/`, the scratch mounts and `/dev/shm`; the browser host mounts no filesystem of its own beneath them (`resolveForBrowser` refuses a scratch mount the tmpfs does not serve).
- Shell images provide `/home/projects` and the normal `/home/maker` home as
  image-backed directories owned by `maker`. Homes, `/root`, and `/srv` use
  the rootfs journal on persistent computers, rather than being hidden by
  RAM-only scratch mounts. `/var/log` and `/var/tmp` also use the persistent
  rootfs; `/tmp`, `/run`, and `/dev/shm` remain volatile. `/var/run` links to
  `/run`. Memory-only computers lose all changes on shutdown.
- A durable `/var/log` includes the service logs images already write there:
  the dinit logs for nginx, MariaDB, PHP-FPM, Redis and the Ruby to-do app
  (for example `/var/log/nginx.log` and `/var/log/php-fpm.log`) survive a
  reload, where they used to start empty on every boot. Those are the logs you
  want after a crash, so this is intended, but it changes what those products
  leave behind: a saved computer keeps its service logs until something
  removes them, and they spend the computer's storage. Temporary and
  memory-only computers still lose them on shutdown.
- `/var/log` is bounded. The regular files under it (the whole subtree, by
  apparent size, holes included) may total at most 64 MiB
  (`VAR_LOG_BYTE_LIMIT` in `crates/runtime-core/src/rootfs.rs`). A write that
  would pass the cap is cut short at it, and the next write that grows a file
  fails with `ENOSPC`; so does an `ftruncate` that would grow past it. That is
  deliberate: a daemon must be able to see the failure instead of believing it
  logged. Overwriting bytes a file already holds spends nothing, and removing
  or truncating a log frees room. The cap bounds the directory and
  rotates nothing: rotation is left to whatever owns each file, and a log
  nothing rotates hits the cap and stops growing until something frees
  space. Files outside `/var/log` are not affected, a file renamed out of it stops counting, and a file renamed
  into it is counted from then on but is not itself refused. It is a rule over
  the live tree, with nothing recorded in the journal, and the same on Node.js
  and in the browser. Only files that have had a name under `/var/log` pay for
  the check; a growing write to a home directory or any other file never
  touches the directory.
- **The image provides `/var/log`; the kernel no longer does.** While it was a
  scratch mount, every machine had a `/var/log` whether or not its image
  shipped one. Now the directory is part of the root filesystem, so an image
  that does not contain it has no `/var/log`, and a daemon opening
  `/var/log/messages` there fails with `ENOENT` until something creates it. The
  image still mounts cleanly, and nothing is capped until the directory exists.
  The kernel does not create it at boot: persistence is enabled after the image
  loads, and its recovery expects the loaded tree to be unmodified, so a
  boot-time `mkdir` would have to be a separate, journaled step on every host.
  Instead the producers provide it: the canonical rootfs `rootfs.kandelo-manifest` declares
  it, `addDinitInit` (every dinit-based image) creates it, and the Ruby to-do
  builder creates it directly. `host/test/var-log-image-contract.test.ts` and
  `host/test/dinit-image-helpers.test.ts` pin that. An image built by other
  means, such as a bare-bones image with no dinit and no syslog daemon, has
  no `/var/log` unless its builder adds one.
- Reading the log. `dmesg` prints the kernel's own message ring -- boot
  details, device first-opens, processes killed by a signal, and every syscall
  a program asked for that Kandelo does not implement. It needs no daemon and
  works on every machine, because the ring is a kernel surface: `dmesg` reads
  it through `/dev/kmsg`, or through `klogctl` with `-S` (served by the
  `kandelo.klog.v1` program extension), which returns the whole buffer in
  one call as `<pri>[seconds.microseconds] text` lines.
  Several readers can follow `/dev/kmsg` at once without taking records from
  each other, so `dmesg -w` and a log daemon coexist.
- Writing to the log. `logger` sends a message through `syslog(3)` to
  `/dev/log`, which is where any ported program's own logging goes. Whether
  anything receives it depends on the image: one that runs the `syslogd`
  service collects messages into `/var/log/messages`, rotated so they stay
  inside `/var/log`'s budget; one that does not has no receiver, and the
  message is dropped. That silence is the specified behaviour rather than a
  gap -- POSIX declares `syslog(3)` to return `void`, so neither `logger` nor
  any other program can be told the message went nowhere. Use `logger -s` to
  see it locally regardless: that also writes it to standard error.
- The Kandelo page creates temporary, resizable, OPFS-backed computers with
  the KIFS v3 transaction journal by default. A new computer starts with at
  least 1 GiB of logical capacity. A downloaded KIFS v3 image becomes the disk
  itself, so the filesystem is written to browser storage once
  ([files](persistence-durability.md#a-library-computers-files)). An image in
  the older format is converted, which writes it a second time.
  Existing computers reopen their saved filesystem format.
  **Release compatibility warning:** saved computers from this release will not
  work in the next release. Export important files before updating Kandelo.
  The app shows this warning when you choose to save a computer: in the
  confirmation for keeping one, and when creating one with saved storage. A
  saved computer then shows a **Warning** tag beside its name in the dock and
  in Library, and clicking it reopens the warning.
  The dock truncates the tag with an ellipsis when space is limited.
  Temporary computers do not show it.
  Transactional software upgrades remain follow-up work; persistence is not a
  cross-release compatibility promise. Incompatible storage is not deleted.
  Each has a stable `?computer=<UUID>` URL that reopens the same computer on
  reload, without downloading its starting image again. **New computer** inside
  **Library** offers **Temporary** (default) and **Saved on this device**; Library
  reopens, renames, keeps, and deletes computers. Both retention modes use the
  same live journal and bounded caches, not manual snapshots. See
  [Computer library and retention](#computer-library-and-retention).
  The OPFS adapter reports a quota error when Chromium returns its
  unsigned no-space value from a positioned write.
  [Runtime reproduction](../tests/runtime-workarounds/CHROMIUM-OPFS-NO-SPACE-BYTE-COUNT/entry.md)
- The explicit experimental persistence controls remain available for
  storage experiments. Their default mode is fixed-overwrite:
  `?experimentalPersistence=<name>` (1–128 ASCII letters, digits, `_`, or
  `-`). Confirming the warning freezes that computer's composed base image
  in OPFS and boots the existing kernel journal with the same name. Reloading
  with the same image URL, profile, and name reuses the exact saved bytes;
  a mismatched identity or damaged image fails boot instead of resetting it.
  The OPFS manifest checks image length and per-MiB chunk digests, plus a
  SHA-256 for saved lazy-asset transport metadata. The page refuses
  boot-link inputs and scripts in this mode, rather than auto-running a
  URL-supplied script against saved state. The default fixed-overwrite mode is
  a developer smoke path, not a general persistent computer: only overwrites
  inside existing regular image files persist; create, append, truncate,
  rename, and metadata changes are unsupported. Restoring a newly saved custom
  image does not re-fetch its
  VFS source; the OPFS manifest also retains lazy-asset transport metadata.
  Older manifests may re-fetch the source. Scoped Pages products authenticate
  their compressed source digest while staging into OPFS. The app, kernel, and
  lazy assets can still need
  the network, so this is not an offline computer. There is no per-computer
  reset or upgrade UI; clearing site data removes this origin's machines
  and other site data. A newly composed base image is streamed into OPFS in
  acknowledged 1 MiB chunks and published only by the current boot. Direct
  VFS URLs and scoped Pages products stage source bytes incrementally in OPFS;
  staging is capped at 64 GiB, independently of the roughly 1 GiB limit on
  legacy in-memory image decoding and of the browser's available OPFS quota.
  This is a transport safety bound, not a promise that the browser can store
  or boot every image below it.
  Positioned composition uses the staging limit, not the legacy resident
  decoding limit. Decoded container bytes and the filesystem's logical block
  ceiling are separate quantities: container framing may extend beyond a
  fully sized filesystem body. Resident-image profiles still limit both
  quantities independently. The Rust parser validates the filesystem and
  supplies its authoritative ceiling. Cross-origin relays can impose smaller
  response limits independently of persistence; same-origin image hosting
  does not pass through that relay.
  Zstd decoding uses at most a 16 MiB window. The image writer reads that
  source through positioned calls rather than an image-sized staging buffer.
  A restored image is read from OPFS in positioned pages with a
  bounded 4 MiB cache, recycling the actual page backings rather than merely
  dropping their map entries; boot reuses one 1 MiB digest window without a
  whole-image JavaScript buffer.
  A separate low-level checked-base API is now under integration:
  `BrowserKernel.initFromOpfsImage({ persistentImageBinding })` accepts an
  expected header identity and explicit data/index cache page counts. The
  Rust reader validates the recorded CRC32C policy and checks
  demanded blocks before returning their bytes; normal reopen does not scan
  the entire base. Its host transport has no hashing or LRU, only one reusable
  64 KiB ordinary OPFS bounce buffer. Real OPFS worker-restart tests pass
  on Chromium, Firefox and WebKit, including journal replay and
  wrong-root refusal without changing the journal. These are desktop-engine
  tests, not actual-phone performance measurements. The source composer publishes this format through version 6 computer manifests.
  CRC32C checks accidental damage; it does not cryptographically bind payload
  content. The opt-in SHA-256 policy (`experimentalPersistenceIntegrity=sha256`)
  was removed; a computer saved with it is refused when opened, and the URL
  parameter is an error.
  Small-image source integration tests cover composition, journal writes,
  publication and reopening in all three engines.
  The frozen WordPress checkpoint still uses its earlier whole-image checks
  and 4 MiB host cache; a rebuilt application checkpoint remains outstanding.
  The positioned Rust image module can now stream a new checked base directly
  to a worker-owned OPFS handle, with separate write/readback progress.
  Browser tests cover aborting unresolved input/progress callbacks, and kernel restart against
  that output. The page wraps the worker's closed-output receipt in an atomic
  saved-computer publication; normal reopen checks only the small header
  before the kernel performs demand verification.
  Common image/journal/index/compaction reads
  reuse one cleared 64 KiB ordinary transport window. Larger requests still
  allocate temporary buffers and are not covered by that fixed-window claim.
  File export uses one factory-owned ordinary chunk destination rather than
  accumulating payload-sized garbage; buffered exports retain owned chunks.
  Snapshot/digest metadata and aggregate process memory still need admission
  and measurement. The 256 KiB dirty-block cache holds
  unsynced writes; `fsync`, `fdatasync`, eviction, and graceful
  destroy flush it. Once initialized, a persistent browser kernel retains its
  exclusive journal Web Lock until the worker acknowledges storage closure and
  terminates; a timed-out destroy retains the lock until the tab closes.
  Normal persistence has no manual checkpoint action. Image creation reports
  bounded byte progress for writing and verification, and low-level export for
  writing and hashing; unmeasured stages remain indeterminate. Automatic compaction retains its
  journal ownership, verification and generation-publication checks.
  The page also leases the computer name across boot and kernel lifetime and
  passes that lease into BrowserKernel. Low-level callers can acquire the same
  computer lock by naming the computer. BrowserKernel refuses persistent boot
  without a computer name or claimed page lease; callers that misname the
  computer can still fork it across different journal names.
  Larger guest writes are split into cache-sized chunks and
  may return a short count after a later writeback failure. Browser termination
  loses unsynced writes without changing
  the last durable image; an abrupt crash can do the same. Image capacity,
  runtime memory, and OPFS quota are distinct limits. Resizable creation returns
  `ENOSPC` when the image's inode table is full. Unlinked files retain their
  inode slots and remain charged in logical block statistics until their last
  descriptor or shared mapping closes. Rust computes the composed block
  footprint with bounded scratch rather than building a snapshot or a
  file-sized list of allocated blocks for each statistics query. It includes
  sparse pointer trees, packed directory records, and deferred-file metadata;
  image loading preserves shared hard-link identities after checkpoints.
  Embedded files now load through a positioned Rust allocation cursor with
  three 4 KiB pointer-page slots. Dense and sparse files retain only a density
  flag and scalar allocation count, not a per-data-block map. Recovery derives
  composed counts before publishing replayed state; writes charge accepted
  prefixes, and truncation precomputes the retained count before committing.
  Cold statistics and namespace space checks use those scalars without image
  reads. Export streams sparse allocations into the writer without temporary
  output lists. Pointer pages retain compact arithmetic runs and fall back to
  one 4 KiB page for fragmented or out-of-order entries; total pointer-page,
  content-extent, namespace, and recovery budgets remain unfinished.
  Shutdown also drains any live compaction task before closing journal/index
  handles, so post-activation cleanup cannot leave it closing a retired
  generation. Unacknowledged shutdown still retains the browser writer lease.
  The current activation-control candidate also records which journal
  generation became writable, separately from its immutable seal. Strict
  recovery refuses a damaged activated generation instead of silently opening
  an older retained journal. Source controls are repaired before target
  mutation, and an unconfirmed activation synchronously stops kernel entry.
  Checkpoint 1.18 includes these changes and remains under broader application
  acceptance; checkpoint 1.17 is unchanged. Older unreleased ABI 51 prototype
  hosts that ignore these records are
  unsupported writers/downgrade targets. See the
  [activation contract](architecture.md#filesystem) and
  [durability coverage](persistence-durability.md#release-acceptance-map).
  Persistent machines on both hosts allow up to 30 seconds for graceful
  shutdown, including queued synchronous storage work, live compaction and
  retirement, process teardown and final sync. This is a bounded wait, not a
  durability acknowledgement: timeout still forces worker-realm termination
  and preserves unconfirmed browser ownership. Nonpersistent machines retain
  their shorter existing deadlines. Storage sync failures remain errors even
  when the worker acknowledges shutdown.
  Browser writer ownership is marked unproven before persistent initialization
  is dispatched, not just after `ready`. A settled `init_error` from the
  exact current Worker now permits the bounded storage-close handshake
  before readiness. Raw image and generation handles enter an ownership
  ledger before validation or publication; failed closes remain unproven
  even if generation cleanup logs their error. Already-admitted OPFS
  snapshot operations drain before final closure, including handle
  acquisition still pending when shutdown starts. Only acknowledged
  storage closure followed by successful realm termination releases the
  leases. Fatal/transport failures, unknown initialization state and
  missing, rejected or malformed acknowledgements remain fail-closed;
  termination alone is not storage-close proof. Such an unconfirmed
  computer remains locked in the page until the tab closes.
  `SDEF` metadata loading uses positioned reads of at most 4 KiB and an 8 MiB
  charged model/field budget instead of allocating the declared section body.
  The image writer admits deferred descriptions before creating output inodes;
  `ENOMEM` identifies this memory policy, separately from disk `ENOSPC` and
  malformed-input `EINVAL`. The budget does not bound namespace clones,
  allocator overhead, other metadata carriers, or aggregate process peaks.
  Rootfs directory loading borrows names from one 4 KiB Rust cursor and retains
  ancestor positions rather than collecting/sorting whole listings or queuing
  sibling paths. Node and all three engines accept a 10,241-node positioned
  fixture through this path. Live namespace size, depth-dependent scratch,
  publication-policy listings and whole-process peaks still need budgets;
  this is not an aggregate memory-ceiling guarantee.
  Post-load FIFO registration also streams borrowed namespace paths and skips
  FIFO-free trees. Reset removes registrations by the backing pipe's rootfs
  device identity rather than walking the tree, preserving foreign-mount
  FIFOs and open endpoints while removing unreachable rootfs aliases. Idle
  named FIFOs have no data buffer. An I/O open fallibly reserves its 64 KiB
  buffer against the kernel's shared ordinary I/O admission pool before
  publishing any endpoint/rendezvous; failure reports `ENOMEM` without leaking
  an fd or false peer. Last I/O close releases buffer memory even while names
  or `O_PATH` references remain; fork and in-flight descriptors retain it.
  These volatile buffers do not consume logical disk blocks or survive a
  reboot. Registry metadata, other pipe/socket buffers and pipe-table backing
  also retain ordinary I/O credits; reset is not guaranteed allocation-free.
  A real guest now creates 1,024 FIFO markers under a 64 MiB kernel ceiling,
  reaches named-buffer `ENOMEM`, reclaims capacity despite a surviving
  path-only fd, and verifies every FIFO after strict reboot and a base-only
  checkpoint boot on all three engines. These checks use persistent profiles;
  they are not whole-process memory or current WordPress-image acceptance.
  Rust reserves inode and reclamation-vector capacity before persistent
  creation commits its journal, and before replay changes the base tree.
  Arena reservation errors report `ENOMEM`; logical inode exhaustion remains
  `ENOSPC`. Final inode release needs no free-index-vector growth. Both hosts
  now configure a shared Rust modeled metadata budget before loading the root
  image: `rootfsMetadataBytes` defaults to the smaller of 64 MiB and one eighth
  of the kernel ceiling, with smaller explicit limits allowed. Retained arena
  capacities, owned names and variable metadata are charged; temporary work
  has separate two-times-resident headroom. An admission failure reports
  `ENOMEM` without a misleading format-rebuild hint or stale-generation
  fallback. This does not yet bound all journal/recovery/FIFO resources or
  whole-process memory. A new real-guest workflow passes on all three engines
  with persistent profiles: a 512 MiB logical image, 64 MiB kernel ceiling and
  64 KiB metadata budget, admission failure, reclamation, strict recovery at
  the same budget, smaller-budget refusal without journal changes, and
  checkpoint recovery. This is not arbitrary namespace or whole-process memory
  acceptance; the broader current-ABI product-image release run remains open.
  A Node integration test mounts a dense file larger
  than 32 GiB, writes and syncs its tail through a guest, then strictly recovers
  that change under a 64 MiB kernel ceiling. This is not a 32 GiB browser
  installation or export result, nor an aggregate process-memory bound.
  Sparse write reservations and partial-tail truncation now query the image's
  positioned pointer metadata; Rust merges those allocations with indexed,
  tail, and dirty journal blocks without collecting a base list for the query.
  A source-read error refuses the mutation without changing its live or durable
  state, while a fully truncated/fenced base is not read. Rust recovery and
  export receive the existing image byte reader explicitly; no reader is
  stored on an inode, and the host gains no new filesystem policy.
  Rust's append-only image writer now synthesizes inode/block bitmap slices
  from scalar allocation-prefix counts rather than retaining growing bitmap
  buffers. This changes neither the on-disk format nor logical capacity.
  Pointer pages, namespaces, inode metadata, and snapshot planning still need
  their separate budgets; implicit bitmaps are not a complete export bound.
  Ordinary writes enforce logical block capacity before accepting each
  cache-sized chunk, including sparse data and indirect-pointer allocations.
  They allow overwriting allocated blocks when full and return an accepted
  prefix or `ENOSPC` for writes that need more space. This includes holes
  inside fixed-overwrite files. Namespace transactions preflight packed
  directory changes, new inode content, and final-reference reclamation before
  publishing their journal records; the cached total changes only after the
  live namespace update succeeds. Partial truncation preserves sparse holes
  instead of allocating zero-filled blocks. On Node and all three browser
  engines, mapped `msync`, `fsync`, and `fdatasync` now report logical `ENOSPC`,
  preserve pending data, and succeed after another descriptor reclaims space;
  the guest checks sparse bytes beyond 9 GiB after journal reboot and
  checkpoint. Persistent verified reads preserve deferred descriptions rather
  than embedding cached content in the next checkpoint. Rust bounds retained
  verified data to four 1 MiB chunks and chunk-hash tables to 8 MiB across
  64 files. ZIP reads use positioned directory indexes and incremental
  DEFLATE decoding instead of whole-archive buffers; only ephemeral roots also
  keep decoded members, within a limit (see `docs/architecture.md`). Raw
  archive verification has its own 8 MiB hash-table and four 1 MiB chunk budgets;
  directory indexes retain at most 4 MiB across 64 archives, with two bounded
  incremental readers. Backward seeks outside decoder checkpoints can require
  prefix decoding again. Closed-asset bundles, URI/namespace metadata, recovery,
  and export still need aggregate budgets. Cold verification reads the complete
  file, and evicting its hash table requires verification again. A 96 MiB
  verified deferred file now survives read, strict reboot, and checkpoint under
  a 64 MiB kernel ceiling
  and an 8 MiB logical disk on Node and all three browser engines; host buffers
  are outside that kernel ceiling. Broader persistence acceptance remains
  unfinished. Stored and compressed 96 MiB archive members also survive guest
  reads, strict journal recovery, checkpoint export, and checkpoint boot under
  the 64 MiB kernel ceiling on Node and all three browser engines. This does
  not measure whole-process peak memory or prove compressed random-read
  performance. Persistent deferred downloads now stream into disposable OPFS
  byte storage, with one download active and at most 64 KiB per storage call.
  Node uses an unlinked temporary file. Browser ownership locks preserve live
  caches while later opens reclaim abandoned stores after worker termination;
  shutdown cancels pending downloads before draining admitted process creators
  and removes its cache. This lets blocked lazy exec work release its creator
  token before the normal dirty-file sync. Every deferred transfer, persistent
  or not, fails with `ETIMEDOUT` after 30 seconds without received bytes;
  empty chunks and retries do not renew that deadline. Transport preparation
  (Node's repository path resolution) runs before that deadline starts, under
  its own 10-minute ceiling. Inspection, prepared exec, and spawn wait for a
  fetch in flight to settle rather than timing it themselves, so healthy
  downloads and preparations longer than 30 seconds succeed. Cancellation
  releases the queue even if a custom fetcher ignores
  its signal; late responses cannot write or become readable. It cannot force
  that fetcher to release resources it owns or interrupt synchronous work.
  The 96 MiB fixture
  now uses a streaming server instead of a whole-file closed asset. Cached
  transport is not an offline recovery source, and its quota is separate from
  logical disk space. Aggregate metadata bounds and workload performance
  remain unfinished. KIFS's per-file size limit
  returns `EFBIG` before accepting unrepresentable growth; writes crossing
  the limit return the accepted prefix. Persistent checkpoints preserve the
  mounted block and inode capacities and refuse an overcommitted snapshot
  with `ENOSPC` rather than growing the disk. A 772 MiB decoded image
  boots under the constrained 768 MiB kernel ceiling in browser tests; this
  does not make mutable POSIX persistence complete.
  Browser quota or eviction can remove OPFS data. If the entire
  computer's OPFS state disappears, its name is
  treated as new; this mode cannot detect a complete eviction. Do not use
  valuable data. For experimental namespace and metadata persistence, a new
  computer may opt into `?experimentalPersistence=<name>&experimentalPersistenceMode=resizable`.
  The mode is part of the saved computer identity, so changing modes under an
  existing name fails closed; use a different name rather than attempting an
  in-place migration. ABI 51 real-page tests on Chromium, Firefox, and WebKit
  boot the shell, create and sync an image-backed file, reload from OPFS,
  append and sync it, and verify it after another reload. They also boot
  WordPress SQLite and WordPress MariaDB, publish a post and upload a PNG,
  then recover without the source VFS route and verify both the post and
  uploaded bytes. Chromium
  crashes and relaunches the browser process immediately after the upload;
  Firefox and WebKit reload the page. A separate
  Chromium real-shell test crashes the browser process after `sync`, relaunches
  the same profile without the source VFS route, and reads the saved file. To
  try this manually, launch the shell, WordPress SQLite, or WordPress MariaDB
  from the gallery, then append
  `&experimentalPersistence=<new-name>&experimentalPersistenceMode=resizable`
  to that machine URL and confirm the warning before writing. Keep the same
  URL and browser profile to reopen it. This remains experimental: OPFS can
  be evicted, full-process crash recovery has only narrow Chromium shell and
  WordPress coverage, power-loss recovery is unproven, and valuable data must
  not be entrusted to it.
- `OpfsFileSystem` — Origin Private File System for browser persistence. Its
  worker assigns session-scoped inode tokens to regular files and uses
  `FileSystemHandle.isSameEntry()` to unify simultaneous opens. Tokens remain
  stable for live handles across supported rename and unlink; unlink followed
  by recreation is a different identity. Device and inode cross the OPFS
  channel as exact unsigned 64-bit integers. A browser that lacks the required
  identity or move primitive reports the unsupported boundary rather than
  substituting a pathname identity. The OPFS proxy owns namespace mutation for
  its origin during a session and sweeps its hidden unlink-while-open orphan
  directory at startup; running multiple independent proxy workers against the
  same origin concurrently is not a supported coherence model. Regular-file
  `fsync()` calls the browser's file-handle `flush()` operation. Directory
  `fsync()` succeeds after already-completed directory operations because the
  File System API exposes no directory flush primitive; it is not an
  additional crash-durability barrier.
- `DeviceFileSystem` — `/dev/null`, `/dev/zero`, `/dev/urandom`, `/dev/ptmx`
- Stable-identity regular files, including OPFS regular files on supported
  browsers, can be shared across process memories through the host mapping
  cache, but updates become visible at syscall boundaries rather than
  immediately on direct loads/stores. Cross-process futex waits/wakes remain
  unsupported; see [architecture.md](architecture.md#shared-mapping-coherence).
- Advisory locking uses `host_fstat` on the live open handle and the same
  backend-qualified identity. If a filesystem backend cannot provide a stable,
  exact identity, locking fails truthfully with `ENOLCK`; it never falls back
  to hashing the remembered path.

### Terminal
- PTY support with full line discipline
- The wasm32 browser shell includes [tmux 3.8](../packages/registry/tmux/README.md) as a lazy program.
  It uses the ordinary guest PTYs, process model, Unix sockets, libevent,
  and package-owned terminfo database; panes are rendered within xterm.
- Interactive stdin via `appendStdinData` for incremental input
- xterm.js integration. The live Shell pane
  (`apps/browser-demos/pages/kandelo/panes/Shell.tsx`) builds its own
  `Terminal`; `apps/browser-demos/lib/pty-terminal.ts` provides a standalone
  `PtyTerminal` for pages that drive a `BrowserKernel` directly.
- Each visited terminal tab retains its xterm renderer and keeps parsing PTY
  output while hidden, including when the primary view shows syslog or another
  demo surface. Revealing a tab refreshes its retained screen without
  reconstructing a full-screen application from the bounded session byte-history
  tail. It fits after visibility is observed and the following animation frame
  lets xterm's suspended renderer resume. Fitting while hidden can leave its
  scroll range sized for the old row count and conceal new output after a resize.
  Only the active tab receives focus or updates its PTY
  dimensions. User-selected scrollback remains selected. Removing a tab
  disposes its renderer/listeners and cancels its visibility observer and
  scheduled fit without touching another terminal's PTY.
- Guest-created PTYs notify the shared Node/browser runtime when input,
  output, a terminal mode transition, or final endpoint closure changes
  readiness. Poll/select/epoll and blocked reads are rescheduled through the
  runtime's existing retry queues; terminal input wakes readers even before
  an output observer attaches.
- The PTY window size (`TIOCGWINSZ`) is the size of the terminal displaying
  it. Only an `attachPty()` call that passes `{ cols, rows }` (the Shell
  pane's fitted xterm) sets it, sending `SIGWINCH` to the foreground process
  group when it changes. Programmatic writers that share the PTY without
  rendering it — boot-link scripts, demo guide and dock actions,
  `runShellCommand`, `interruptShellForeground` — attach without a size and
  leave the winsize alone, so a full-screen program they launch (`vim`,
  `nano`) fills the visible terminal. A PTY started before any terminal
  reports a size starts at 80×24 until the first sized attach.

#### Terminal fonts

The browser Shell loads a small Noto Sans Mono webfont before xterm measures
the terminal grid. Additional scripts and symbols use self-hosted WOFF2
subsets. The app builds its character coverage catalog from the fonts' actual
glyph maps and loads it when output first goes beyond Latin-1. Terminals in the same
page share in-flight requests and loaded faces. The fonts belong to the browser
app and are available with any guest image.

On a font miss, the Shell holds output briefly so xterm can measure the new
face before displaying it. A slow load can hold at most 400 ms, 256 KiB, or
512 chunks before output resumes with available fonts. A later successful load
updates the renderer. The initial base font has a separate 1.2-second limit and
uses the browser's monospace stack on failure. With a caller-supplied font
family, the standalone `PtyTerminal` uses that family directly.

The shipped glyphs cover the pinned `cool-ascii-faces` corpus. Glyph coverage
does not establish cross-cell combining, bidirectional layout, or contextual
shaping in xterm. The catalog gives Japanese CJK subsets priority for shared Han
characters and uses the other regional subsets for additional glyphs. See
[font notices](../apps/browser-demos/public/terminal-fonts-OFL.txt) and
[supplemental font sources](../apps/browser-demos/assets/terminal-fonts/README.md).

#### Clickable links

URLs in terminal output are clickable and always open in a new tab. Both plain
text URLs and OSC 8 hyperlinks go through one policy, decided by
`classifyTerminalLink` in `web-libs/kandelo-session/src/terminal-links.ts` and
wired to xterm.js by `apps/browser-demos/lib/terminal-links.ts`:

- **Third-party destinations** open with `rel="noopener noreferrer"`. A Kandelo
  page URL can carry machine state — a `#k1=` boot descriptor, a share link —
  so the `Referer` header is withheld from anything that is not this machine.
- **Same-origin destinations**, including the machine's own web surface, open
  with `rel="noopener"` and do send a referrer.
- **Loopback URLs an in-machine program printed** (`localhost`, `127.0.0.0/8`,
  `0.0.0.0`, `[::1]`, `[::]`) name a port in the *machine's* network namespace,
  not on the user's computer. The service-worker HTTP bridge forwards exactly
  one machine port to the app prefix, so such a URL is rewritten onto that
  prefix — `http://localhost:8080/wp-admin/` becomes
  `<origin>/computer/<name>/wp-admin/` —
  and only when its port matches the bridged one.
- **Loopback URLs on any other port, or with no bridge running, are not
  linkified at all.** Nothing forwards them, and a click that silently landed
  on the user's own machine would be worse than plain text.
- Only `http:` and `https:` are linkified. `javascript:`, `data:` and `file:`
  URLs a program writes are never clickable.
- An **OSC 8 hyperlink** lets a program choose the visible text and the
  destination independently, so the text can misrepresent where the link goes.
  Following one to a third party keeps xterm.js's confirmation prompt, which
  names the real destination; only the referrer behavior changes. (xterm's
  built-in handler navigates with `window.open` + `location.href`, which does
  send the `Referer`.)

### Framebuffer (`/dev/fb0`)
- 640×400 BGRA32 packed-pixel framebuffer; exclusive process owner.
- The guest pixel buffer lives in its process memory. Browser scanout copies
  those pixels every 16 ms into a fixed-size shared display buffer; the canvas
  never receives the process's full address space. Write-based bindings already
  forward pixel deltas. Node consumers retain direct guest-memory presentation.
- Framebuffer messages carry an execution generation. Exit and exec stop that
  generation's scanout copier and await UI removal of its display binding;
  delayed old-image messages cannot disturb a successor with the same PID.
  Memory growth needs no UI rebind because the copier reads the current guest
  buffer on each tick. Browser consumers use the framebuffer handle rather
  than `getProcessMemory()`.
- `host/src/framebuffer/canvas-renderer.ts::attachCanvas(canvas, registry, pid, opts)` is the consumer-side renderer.
- Keyboard input: the demo page maps focused browser `KeyboardEvent` values to Linux input keycodes, encodes them as MEDIUMRAW bytes, and feeds them through `appendStdinData(pid, …)`; fbDOOM-style software decodes those bytes from the tty. Ctrl+Shift+Esc is reserved as the host escape from keyboard capture.
- The same keys also reach the machine keyboard device `/dev/input/event0` as evdev key events while the framebuffer canvas holds focus, as every key reaches both the console and evdev on Linux. That lets a program bind `/dev/fb0` without a terminal: the retro ROM exchange handler starts the emulator with stdin on `/dev/null`, and the emulator then reads `/dev/input/event0`. A program reads one source, never both, or it sees every key twice; the retro emulators read their terminal when they have one. Images that declare `evdev-input` already feed evdev from their display surface; for other images the shell attaches the evdev source scoped to the KMS canvas and the focused framebuffer canvas (`apps/browser-demos/pages/kandelo/kernel-host/live-setup.ts`).
- Limitations: `fork` does not auto-bind the child; multi-buffering / vsync via
  `FBIOPAN_DISPLAY` is a no-op. Device/CRTC-owned surfaces, per-handle rights,
  serialized presentation, and multi-writer/compositor ownership remain
  follow-up work.

### kgpu display

> **GL programs on one machine must trust one another.** Every GL program
> runs in the machine's memory group and shares its memory with the
> compositor, terminals and other GL programs there
> ([kgpu security model](architecture.md#security-model)).

Every machine is a kgpu display machine (since the Rust GPU switch; Rust
GPU slice 5 introduced them). Its GPU buffers are kgpu BOs, and KMS
scanout, gamma, the cursor and the vblank clock belong to the GPU
worker's executor. The display is the default framebuffer of the GPU
worker's own WebGL 2 canvas. Each presented frame is
`transferToImageBitmap()`'d and posted to the kernel worker, which relays
it to `BrowserKernelOptions.displayPort`; on the page,
`attachKgpuDisplaySink(canvas, port)` (`host/src/kgpu/display-sink.ts`)
shows it with a `bitmaprenderer` context and acknowledges it. At most one
frame is unacknowledged; later ones are skipped, not queued. Why a relay
and not the page canvas transferred into the GPU worker: such a canvas
dies with its worker, and the display must survive a GPU-worker restart.
The kernel worker has no presenter of its own, and the old GL stack's
requests answer `ENODEV`
([architecture](architecture.md#the-presenter-and-the-display-sink)).

The GPU worker starts at the first kick, so a computer that never draws
pays only for its construction. A deployment that does not serve the GPU
executor boots computers without a GPU: the device goes down at the first
kick, KMS flips still complete on the kernel worker's timer vblanks, GL
answers `ENODEV`, and an image profile with `kms` fails at boot with
"this computer needs the kgpu GPU executor, which this deployment does not
serve". The driver serves only programs in the memory group that has the
GPU, which a `kms` profile's display programs create or join when they
start. A machine's memory-group budget has a default, so no deployment
setting enables it.

Engines: the relay, the presenter's formats and pacing were measured on
Firefox 155, WebKit 26.6 and Chromium 153 in Playwright. EGL
windows on GBM and Wayland present through it on
Playwright headless Firefox 155, WebKit 26.6 and Chromium 153
(`kgpu-egl-gbm.spec.ts`, `kgpu-egl-wayland.spec.ts`, and dEQP-EGL on a GBM
display; [conformance](graphics/kgpu-conformance.md)). Native
Safari and iOS are unverified.

**The four demo computers (Rust GPU slice 6).** The Freeciv, ScummVM,
SDL2 and modeset computers are kgpu display machines
whose programs run grouped on the Rust driver. On Playwright headless
Firefox 155, WebKit 26.6 and Chromium 153 against the canonical products,
each boots, presents through the sink, takes one input it acts on and
retires its GPU worker at a machine switch, and a framebuffer Activity
runs on the modeset computer, and the shell left after the Freeciv
client quits is ordinary (`kandelo-kgpu-demos.spec.ts`, 6 of 6 on each
engine, at slice 6); the ScummVM dock fetches and starts Mystery House and
Beneath a Steel Sky on each engine; and the browser-memory gate's machine
switch boots the Freeciv computer four times on each, retiring its GPU
worker each time (on WebKit, which lists no nested workers, inferred from
the host's `terminate()` and the realm's end). Native
Safari and iOS are unverified.

**LÖVE (Rust GPU slice 7 Task 7).** The LÖVE computer is a kgpu display
machine too: `love` links the driver, its grouped output runs in the
machine's memory group, and an ordinary `love` outside a group fails at
`eglInitialize` with the driver's one-line diagnostic. A LÖVE program
started from a shell on that computer runs through
`kandelo-page-terminal --display=kms`. The driver exposes
`GL_OES_texture_npot` for it: LÖVE allocates every level of a mipmapped
image with `glTexImage2D`, NPOT ones included, which ES 2.0 alone
refuses. Firefox runs of the LÖVE spec on the rebuilt driver are owed.

**raylib (OpenGL ES 3.0).** The raylib examples computer is a kgpu
display machine whose programs are OpenGL ES 3.0 programs: raylib 6.2 is
built with `GRAPHICS_API_OPENGL_ES3`, so SDL creates an ES 3.0 context on
kandelo-gl and rlgl compiles GLSL ES 3.00 shaders. It boots
`raylib-gallery`, which starts each upstream example as its own grouped
process on the same display and returns when it exits
([package README](../packages/registry/raylib/README.md)). The examples
that ship their own shaders load upstream's GLSL ES 1.00 vertex and
fragment shaders, which an ES 3.0 context runs. Examples that ship only a
GLSL ES 1.00 fragment shader cannot link it with rlgl's GLSL ES 3.00
vertex shader and are left out. Examples that set `FLAG_MSAA_4X_HINT`
get a window config with `EGL_SAMPLES` 4. The Node test
(`host/test/kgpu-demos.test.ts`) checks the gallery's and two examples'
context versions on the WebGL 2 double, and that the multisampled
example's window is four-sample storage resolved by blits; the double
keeps one value per pixel, so only a browser shows antialiased edges. The
browser spec (`apps/browser-demos/test/kandelo-raylib.spec.ts`) has not
yet run on any engine.

**SNKRX's arena simulation rate on Firefox has a thin margin.**
`apps/browser-demos/test/kandelo-love-snkrx.spec.ts` requires 48 fixed
updates/s (80% of the game's fixed 60/s). After the LÖVE audio-module fix,
Firefox measured 48.5-53.3 in three runs (Chromium 58-59, WebKit 57-58);
before it, 44-47, when the case was briefly marked as an accepted failure.
Firefox's ordinary execution is slower than Chromium's (Box2D and Vorbis
take 1.4-1.5 times as long), and grouped translation still costs 2.5-5x,
so a loaded machine can push Firefox under the floor. The follow-ups that widen
the margin are translator loop hoisting and lower syscall latency.

### Mouse input (`/dev/input/mice`)
- Canvas input sends relative PS/2 packets to the kernel worker through `mouse_inject`. A Modeset motion that exceeds the signed-byte range sends its ordered packets together. The worker calls `kernel_inject_mouse_event` for every packet and schedules one reader wake pass after the batch. The same kernel queue supplies `read("/dev/input/mice", …)`. The absolute evdev feed and button transitions keep their existing order.
- **Pointer Lock recommended.** The DOOM demo calls `canvas.requestPointerLock()` on first click so the browser delivers unbounded relative motion (`MouseEvent.movementX/Y`). Without pointer lock, `clientX/Y` deltas clamp at the canvas edges and feel sluggish for first-person controls. Press `Esc` to release the lock.
- Browser `deltaY` is positive-down; the demo inverts it before injection so the kernel queue holds canonical PS/2 (positive-up) deltas.
- Browser `MouseEvent.button` (0=L, 1=M, 2=R) is mapped to PS/2 button bits (bit0=L, bit1=R, bit2=M). Right-click suppresses the browser context menu via `contextmenu` `preventDefault()`.
- Single-owner device (one process can hold `/dev/input/mice` open at a time; second open from another pid returns `EBUSY`).

The machine's evdev keyboard source remembers the code delivered for each
held key and forwards its release even when focus has moved to browser UI.
Window blur and source shutdown release delivered keys, modifiers, and owned
pointer buttons; queued paste keys are discarded. A modifier-click reconciles
the keyboard state before the display forwards its button press. The Modeset
pane releases both PS/2 and evdev buttons on pointer cancellation, lost pointer
capture, window blur, and input teardown, retaining the last absolute position.
See [the pointer input measurements](measurements/2026-11-27-pointer-input-batch.md).

### Audio output (`/dev/dsp`)

Automated browser tests use the shared `playwright-test.ts` fixture to keep
speaker output silent by default. It inserts a zero-gain final Web Audio
output while guest PCM, worklets, analysers and autoplay policy remain active.
The fixture applies before test-owned pages run, including public HTML,
persistent profiles, reused servers and production previews. Chromium and
Firefox also retain their native output-mute settings. Audible test playback
requires `KANDELO_PLAYWRIGHT_AUDIBLE_AUDIO=1` inside the dev shell. System
speaker and microphone settings are never changed by the test policy.

- The kernel exposes a playback-only OSS `/dev/dsp` frontend over its generic
  PCM stream core. Applications may write U8, signed 16-bit little-endian, or
  signed 16-bit big-endian mono/stereo PCM at 8–192 kHz. The kernel converts
  every stream to its 48 kHz stereo S16 device stream; the worklet converts
  that to the browser output format. Web Audio types are not exposed to
  guests.
- The queue is bounded and backpressured. It defaults to four 1024-byte
  fragments (4096 active bytes), within a fixed 65,664-byte transport
  allocation (128-byte control header plus 65,536-byte ring).
  The kernel never drops the oldest samples. Blocking writers sleep for
  capacity, nonblocking writers receive partial progress or `EAGAIN`, and
  `POLLOUT` requires at least one free fragment. Writes may end between PCM
  frame boundaries: later writes continue the same byte stream, while a drain
  pads only a terminal incomplete frame with format-appropriate silence.
- An `AudioWorkletProcessor`, running on the Web Audio render clock, reads the
  bounded PCM mirror, advances its consumer cursor, and outputs silence on
  underrun. A relay in the kernel worker copies newly produced bytes and
  configuration into an independent 65,664-byte shared buffer, and returns
  worklet consumption, underrun and fatal-error publications to Rust. Absolute
  cursors, discard floors and generations preserve one queue and its existing
  capacity; the relay never consumes audio or adds buffering capacity.
  Neither browser main nor the persistent AudioWorklet receives kernel memory.
  The mirror travels over a transferred MessagePort directly to the worklet;
  audio-activity notifications reach the UI as plain messages. The worklet
  remains the only playback clock. Browser-provided Float32 output buffers are
  transient. Consumption wakes blocked writes, `poll()`, and
  `SNDCTL_DSP_SYNC`/close drain waiters in the kernel worker.
- The default 4096-byte queue is about 21.3 ms at 48 kHz stereo S16. A normal
  128-frame worklet render quantum adds about 2.7 ms at 48 kHz; the browser's
  `AudioContext.baseLatency` and `outputLatency` are device-specific and must
  be measured separately. Machine teardown first waits for the shared PCM ring
  to drain. Driver close refuses new resume/suspend requests and allows up to
  three seconds for a native transition already in progress. Starting an
  idle output can take nearly two seconds even after trusted input. The
  worklet keeps its separate detach acknowledgement deadline before the
  driver suspends the context. If the context is running, it then suspends it so Web
  Audio hands already-rendered blocks to the output device and waits a bounded
  interval covering the reported base/output latency and final render quantum
  before disconnecting this machine's worklet. The processor clears both mirror
  views and closes its connection before acknowledging terminal detach; later
  render callbacks return false. Disconnecting alone does not end a source
  processor that keeps returning true. The independent mirror bounds retained
  wrappers without retaining the kernel's address space. A missing acknowledgement
  is reported and prevents further shared audio attachment until reload, but
  does not block replacement kernels or persistent-storage handoff. A pending
  context transition similarly quarantines shared context reuse; late completion
  does not reopen a closed driver or clear quarantine. Admission is checked
  again after asynchronous module acquisition. Preparation failures after node
  construction must retire that node rather than discard its ownership record.
  The shared context stays open for subsequent machines to avoid a suspected
  WebKit context-close rendering-thread leak recorded in the runtime registry
  ([`WEBKIT-AUDIOWORKLET-CLOSE-LEAK`](../tests/runtime-workarounds/WEBKIT-AUDIOWORKLET-CLOSE-LEAK/entry.md));
  explicitly supplied private contexts are closed. A suspended or interrupted
  context is never resumed implicitly during teardown.
- **A user gesture is required.** Preparing the PCM driver may leave its
  `AudioContext` suspended. The application must call the session audio-resume
  path from a click, keypress, or other browser-recognized activation. A bare
  modifier key such as Shift is not activation in Chromium or Firefox. The
  browser holds an early resume pending, so the driver repeats the native call
  on every later resume request; the first one made after real activation
  starts the context. If the
  context is suspended or interrupted, the consumer cursor intentionally
  stops: the queue fills, writers apply backpressure, and drain/close stays
  pending instead of pretending audio played. Resuming the context continues
  from the queued position.
- **Audio demand is a separate signal from audio state.** Every machine gets a
  PCM transport at kernel ready, so the sink's state (`unprepared`,
  `suspended`, `running`, `error`, …) says nothing about whether anything in
  the machine wants audio. The kernel already publishes demand in the shared
  control header: a guest `open()` of `/dev/dsp` bumps the monotonic
  `generation` and leaves `state` non-closed, while the host's transport claim
  touches neither. `KernelHost.getAudioActivity()` /
  `subscribeAudioActivity()` report that, latched for the machine's lifetime,
  and the browser app shows its audio warning only when demand is set — so a
  shell machine stays silent while a machine that has opened the device still
  surfaces a suspended, errored, interrupted or unavailable sink. The latch is
  what keeps the warning up after a program that played one short sound exits.
  The current candidate does not attach a worklet to that transport at ready
  when no guest has opened the device. A trusted resume primes and resumes the
  shared audio context synchronously without exposing kernel memory. Native
  demand then binds the normal worklet to the same already activated context;
  the existing 500 ms activity sample runs independently of UI subscriptions.
  Explicit `prepareAudio()` still prepares the sink immediately. Shutdown
  stops automatic demand admission and suspends a primed, unused context
  without inventing a worklet detach acknowledgement. Actual attached
  transports retain the strict acknowledgement requirement described above.
  A bounded preparation wait quarantines an unresolved worklet load; a late
  continuation cannot attach a transport to a closed driver. Transport
  descriptors are not held across that module-load await or in the public
  preparation/resume wrappers' async frames. Checkpoint 1.19 application
  acceptance is pending; this is not a diagnosed fix for the separate mixed
  WordPress runtime stall.
- Browser policy suspension and interruption are recoverable and do not poison
  the stream. A permanent worklet, processor, or sink failure is latched into
  the shared transport instead: blocked calls wake, `write()` and drain return
  `EIO`, `poll()` reports `POLLERR`, and final close releases the exclusive
  device after discarding only the tail that can no longer be played. A fatal
  failure during an orphan drain likewise discards the unplayable tail and
  releases ownership instead of wedging subsequent opens.
- Each `open()` gets its own virtual channel, so several programs play at
  once; `dup()` and inherited descriptors share one channel. The kernel
  converts and mixes the channels into one 48 kHz stereo S16 device stream,
  the only stream the worklet sees. Up to 16 channels may be open; the 17th
  `open()` gets `EBUSY`. Explicit final close drains that channel only. Exit
  or `CLOEXEC` leaves any queued tail playing as an orphan, which never keeps
  the device busy: once mixed, its channel is released, even while the page's
  audio has not started. `RESET` is the explicit way to discard a tail. A caught signal can interrupt a blocked write, drain, or
  explicit close; write and drain honor `SA_RESTART`, while interrupted close
  leaves the fd valid for the caller to retry.
- Capture, duplex, `mmap` and OSS `/dev/mixer` devices are not implemented. `open(O_RDONLY)` and `open(O_RDWR)` fail with
  `ENOTSUP`, so browser software does not discover a fake recording device.

Node uses the same transport and state transitions. Its default headless sink
advances the consumer position from elapsed wall-clock time at the configured
sample rate and emits consumed bytes to an optional observer; it never drains
the queue instantaneously or keeps a second PCM copy. Running ticks follow the
negotiated fragment duration, preserve fractional-frame drift, and use 10 ms
idle polling. Applications therefore see the same write and SDL callback
pacing even when no physical Node audio device is attached.

## Browser Demos

Located in `apps/browser-demos/pages/`:

Run `npm run typecheck` in `apps/browser-demos` to check the application and
its Node unit tests. The production compiler retains every `lib/` and
`pages/` source root; `tsconfig.node-tests.json` checks every `*.test.ts`
file selected by the Node unit runner, including tests outside those two
roots. The aggregate checker rejects missing roots, overlapping contexts,
and production files assigned to the test context. `npm run build` uses
this same preflight before Vite.

These contexts grant different runtime capabilities. Shared host imports
contain genuine Node branches, so the compiler needs the declared Node
library types as well as browser types. That does not authorize Node APIs
in browser application code: the checker audits all transitive app-authored
modules and rejects Node runtime imports and values, including Node-only
methods on otherwise shared APIs. Local names and real DOM APIs remain
valid. Node test declarations never replace the production source check.
The TypeScript JavaScript API parses that inventory and resolves capability
symbols; the declared `tsc` command performs both complete strict compiler
checks without filtering diagnostics.

The app imports the generated VFS product catalog. In a fresh worktree,
initialize the pinned submodules, then use its normal metadata producer:

```bash
host_target="$(rustc -vV | awk '/^host/ {print $2}')"
cargo run --locked -p xtask --target "$host_target" -- vfs products generate \
  --source images/vfs/products --out images/vfs/products/generated/catalog.json
cargo run --locked -p xtask --target "$host_target" -- vfs products check \
  --source images/vfs/products --generated images/vfs/products/generated/catalog.json
```

Run these commands through `scripts/dev-shell.sh` from the repository root.
Catalog generation reads the declared product and license sources; it does
not build the SDK or packages. Normal browser builds still prepare their
kernel, image writer, images, and package artifacts through `run.sh`.

| Demo | Software | Boot pattern | Features |
|------|----------|--------------|----------|
| simple | C programs | legacy spawn | Basic file I/O, printf |
| shell | bash + coreutils | legacy spawn | Interactive shell with exec, pipes, PATH lookup |
| python | CPython 3.13 | `kernel.boot` | REPL + script runner |
| perl | Perl 5.40 | `kernel.boot` | REPL + script runner |
| php | PHP CLI | `kernel.boot` | Script execution |
| ruby | Ruby 3.3 | `kernel.boot` | REPL + script runner |
| node | SpiderMonkey-backed Node-compatible runtime + npm 10.9.2 | `kernel.boot` | xterm REPL; `npm install` reaches the real registry via the host fetch |
| erlang | OTP 28 BEAM | legacy spawn | Erlang VM, message passing |
| nginx | nginx | dinit | Static file serving via service worker |
| nginx-php | nginx + PHP-FPM | dinit | FastCGI, fork workers |
| nginx-python | nginx + Python (wsgiref) | dinit | Reverse proxy to a standard-library WSGI JSON API over SQLite |
| mariadb | MariaDB 10.5 | dinit | SQL database with threads (Aria/InnoDB) |
| redis | Redis 7.2 + PHP CLI | dinit | Shared voting board plus phpCacheAdmin command console/key browser on 8080, backed by Redis on 6379; share through activity invitations |
| wordpress | nginx + PHP-FPM + WP | dinit | Full stack with SQLite |
| lamp | MariaDB + nginx + PHP-FPM + WP | dinit | Full LAMP stack; website and interactive MySQL connection invitations to the same WordPress database |
| mariadb-test | MariaDB + mysqltest | dinit + spawn | Playwright-driven mysql-test runner |
| benchmark | (per-suite) | legacy spawn | Micro-benchmarks + WordPress + Erlang ring |
| network | bash + GNU Netcat + curl | `kernel.boot` x 3 | Boots multiple local Kandelo machines and verifies UDP datagrams, TCP streams, and HTTP over virtual TCP |
| doom | fbDOOM | legacy spawn | `/dev/fb0` framebuffer + canvas renderer + keyboard via stdin + mouse via `/dev/input/mice` (pointer-locked) + SFX **and** OPL2-synthesized music via `/dev/dsp` → AudioContext. The shareware `doom1.wad` is a deferred file of the image: the kernel fetches it from a commit-pinned CDN URL when the game first opens it, and checks its size and SHA-256. No IWAD ships in the package archive. The image's `/usr/bin/fbdoom` is a launch wrapper around the lazy `/usr/libexec/fbdoom`: on first launch it writes `screenblocks 10` (the full-width view with the status bar, rather than Doom's default view inset in a tiled border) into a missing `~/.fdoom.tar/default.cfg`, Doom's own per-user config (fbDOOM reads it at startup and saves its settings there when it quits, as every Doom does; doomgeneric had compiled both out), because Doom has no system-wide config. The managed shareware WAD is installed at `/usr/share/doom/doom1.wad`; custom exchange WADs use `/var/games/doom/user.wad`. Saves live in `$HOME/.fdoom.tar/savegame/doomsav0.dsg` through `doomsav5.dsg`, and persist on saved or temporary disk-backed computers. Doom does not autosave on quit: use Save Game (F2), then Load Game (F3) after restarting. Doom's Screen Size option still changes it. |
| sdl2 | SDL2 GLSL playground | dinit | Live-coding shader editor on SDL2's KMSDRM backend: gap-buffer editor left, GLES2 fragment shader on `/dev/dri/card0` right, chip synth / sound shader through `/dev/dsp`. The binary comes from the `sdl2-demo` package as a lazy file in the image, fetched when the profile first runs it; its shader presets are baked into the image. It runs as a grouped program on a kgpu display machine, rendering through `kandelo-gl` on the kgpu GPU worker (Rust GPU slice 6). A `BrowserInputSource` feeds the keyboard and wheel into `/dev/input/event{0,1}`; the Modeset pane owns the pointer and injects absolute coordinates via `sendPointerAbs` in the program's mode pixels, mapped through the letterbox rectangle Rust publishes in the pane's stats (`web-libs/kandelo-session/src/kms-pointer.ts`). |
| modeset | modeset.c | dinit | GLES2/EGL port of Pavel's WebGL fluid simulation (bloom, sun rays, shading), steered by the mouse through `/dev/input/mice`: each frame renders through `kandelo-gl` on the kgpu GPU worker (a grouped program on a kgpu display machine, Rust GPU slice 6), swaps, and waits on a real `drmModePageFlip` on `/dev/dri/card0`. The binary comes from the `modeset` package as a lazy file in the image, fetched when the profile first runs it; the image's `init.shellCommand` (`/usr/bin/modeset`) starts it. The Modeset pane shows the GPU worker's presented frames: a display sink draws each ImageBitmap with a `bitmaprenderer` context on the pane's own canvas, which is never transferred, and the pane shows a live PAGE_FLIP counter chip. |
| scummvm | ScummVM 2026.3.0 | dinit | SCUMM engine fullscreen on SDL2's KMSDRM backend with OSS audio, as a grouped program on a kgpu display machine — see [ScummVM demo](#scummvm-demo). The image declares `/usr/bin/scummvm`, a wrapper that sets SDL's environment and the user's config, then execs the lazy engine. Dock actions fetch and play the freeware games the ScummVM project distributes; any other game is a zipped upload. |
| freeciv | Freeciv 3.2.6 SDL2 client + server | dinit | Lazy game/data archive, GLES2 presentation through `kandelo-gl` on the kgpu GPU worker (the client is a grouped program on a kgpu display machine, Rust GPU slice 6; the server uses no GPU), and direct TCP multiplayer through network sessions. The Freeciv game session activity hosts on port 5556, and players join the session host. Audio and multicast discovery are disabled; see [Freeciv](../packages/registry/freeciv/README.md). |
| love | Native LÖVE 11.5 games | dinit | SDL2 KMSDRM/EGL/GLES port, a grouped program on a kgpu display machine rendering through `kandelo-gl` on the kgpu GPU worker (Rust GPU slice 7), with Pong, Snake, Breakout, Asteroids, BYTEPATH and SNKRX selectable through the Games dock menu. Starts Pong; switching restarts the process with the selected game directory. The executable and game tree download lazily. SDL2/OSS audio output was verified in Chromium on the old GL stack; on kgpu the LÖVE spec has run on Firefox (and its changed cases on WebKit), and the Node `love-audio` test checks the PCM path. Steam integration is disabled. See `packages/registry/love/README.md` for the port's compatibility boundaries. |
| omarchy | wlcompositor (dwindle) + dbus-daemon + Quickshell (wallpaper, bar, launcher, notifications, OSD, lock screen) + qtgallery | dinit | Omarchy-shaped desktop — see [Omarchy desktop demo](#omarchy-desktop-demo). The image declares `/usr/bin/omarchydesktop`, which starts a session bus, the compositor and the Quickshell shell; windows, including the Qt gallery, are opened from the launcher and keybinds. The shell's binaries are lazy files of the shell image, fetched when the machine boots: `quickshell.wasm` (82 MB), `qtgallery.wasm` (26 MB), `foot.wasm` (6.5 MB) and `dbus-daemon.wasm` (1.5 MB). The desktop data archive also fetches on first read; the terminal-only boot does not download it. |

The "Boot pattern" column reflects how the demo enters the kernel:
- **`kernel.boot`** — exec the language interpreter as the first user process.
- **dinit** — exec dinit as the first user process (PID 100), which brings up the per-demo service tree; PID 1 remains synthetic.
- **dinit + spawn** — dinit boots the supervised services; the page spawns transient binaries (e.g. mysqltest) via `kernel.spawn()`.
- **spawn** — the page calls `kernel.spawn(programBytes, argv)` for each binary on a booted machine, and the Rust kernel allocates the PID before the worker launches it.

### Desktop demo selection

Cage and Sway shared-memory desktops support Chromium and Firefox within the opt-in preview contract. WebKit is experimental: repeated live desktop replacement can time out during Worker retirement, leaving the computer locked because storage quiescence is unconfirmed. This failure reproduced on both the scanner candidate and the preceding qualified runtime; its cause is unresolved. The [current receipt](measurements/2026-11-25-shared-memory-scanner.md) supersedes the support claim in the earlier [WebKit qualification](measurements/2026-11-25-shared-memory-webkit-qualification.md), retaining those successful runs as historical evidence. Native Safari and iOS remain untested. WebKit retains its 512 MiB group preallocation workaround; no memory saving is implied.

The public desktop selection is Cage with Foot, Sway with its native bar, and the Sway configuration using SFWBar. The supported build includes the custom Wayland compositor (`wayland-demo`) as a test fixture, whose suites are skipped until it has a grouped output (below). labwc's port source stays in the registry, but labwc is excluded from the supported build and its specs are skipped. Omarchy and its exclusive dependencies, including Quickshell/Qt, are available for explicit builds. The `desktop-data` package supplies shared fonts, keymaps, and Foot and Sway configuration.

The retained gallery profiles use `browser-main-shell`. Desktop Activities
select the shared backend for their own process family in the same computer;
ordinary shell programs keep ordinary execution and normal files retain the
computer's storage policy. The shell supplies independently lazy SDK
alternatives without replacing ordinary executable identities. Custom image
metadata cannot grant the host capability. SFWBar links its application-menu
implementation into its executable. A grouped process loads a side module
through its translated variant, which the package build derives for every
side module of a package with a grouped output (ScummVM's engine plugins,
installed Node's Amaro and Undici libraries); a library without one fails
`dlopen` with a `dlerror` naming the boundary. See [the shell desktop contract](shared-memory-groups.md#ordinary-shell-image-integration).

### Wayland desktop demo (retired from the default build)

The desktop browser test boots a dedicated VFS image with the `wayland`
profile (`kms`, `evdev-input` and the `memory-group` backend) and four
programs from the `wayland-demo` package. Since the Rust GPU switch the test
and its Node twins are skipped: every machine is a kgpu display machine,
which gives dumb buffers only to memory-group processes, and
`wayland-demo` has no grouped output yet. Converting it is a recorded
follow-up ([future improvements](future-improvements.md#run-the-wlcompositor-smokes-grouped)).
What follows describes the compositor as built.

- **wlcompositor** — a floating-window Wayland server (`wl_shm`,
  `xdg_shell`, `wl_seat`, `wl_output`) built on the wasm32 libwayland
  port. It opens `/dev/dri/card0`, becomes DRM master, and composites
  all client windows (wallpaper + CSD titlebars + focus border) —
  **on the GPU** through the kgpu driver (see below), with a CPU
  dumb-bo blit fallback — while committing real `drmModePageFlip`
  ioctls. Input arrives through the real libinput stack (libevdev on
  `/dev/input/event*`).
- **wlclock** — an animated analog clock (paced by `poll` timeouts;
  hands/ticks drawn with wpkdraw's anti-aliased primitives).
- **wlpaint** — a pointer-driven painting canvas.
- **wlterm** — a libkwl VT100 terminal running a forkpty'd `sh` (bash, as in every Kandelo image).

wlterm's key translator keeps XKB function/modifier keysyms separate from
text. Shift, Control, Alt and lock-key presses write no PTY bytes; supported
navigation/control keys retain their explicit terminal sequences. This keeps
physical Shift transitions from inserting invisible characters into shell
commands. The VT100 core's native regression covers that distinction, and
the Cage browser check requires a command containing uppercase letters and
shifted punctuation to parse and exit successfully.

**GPU compositing.** At boot wlcompositor takes the ordinary KMS
compositor path that SDL's KMSDRM driver also uses: an EGL display on its
own GBM device (`EGL_PLATFORM_GBM_KHR`), an OpenGL ES 2.0 context, and an
EGL window on a GBM surface. When that succeeds it composites with GLES 2.
It maps every `wl_shm` pool fd that arrives over `SCM_RIGHTS`, as `wl_shm`
specifies, and uploads each committed buffer from that mapping with
`glTexImage2D`/`glTexSubImage2D`. A client dma-buf is imported with
`eglCreateImageKHR(EGL_LINUX_DMA_BUF_EXT)` and bound with
`glEGLImageTargetTexture2DOES`, so the texture shares the client's BO.
Frames render as textured quads (wallpaper texture + z-ordered windows +
focus border); `eglSwapBuffers` finishes each one and the GBM bo it
produced is added as a framebuffer and page-flipped, so the output moves
atomically between complete frames. PAGE_FLIP completions pace frame
callbacks and the flip counters. The compositor prints a one-shot
`WLC_RENDERER gpu|cpu` marker; `WLC_NO_GPU=1` forces the CPU path, which
blits committed buffers into the dumb-bo scanout. Either way the GPU
worker's presenter shows the scanout.

The desktop itself also fills the pane. A machine declaring `kms` mounts
its display pane as soon as the kernel is attached — hidden while booting, but laid out, so it has its real size —
and the boot flow waits for that pane's first size report before starting
init or the machine's command. The kernel then advertises a preferred
mode derived from the pane's reported size (`kernel_kms_report_display`;
see the `displayMaxSize` rules below). The wait is
bounded at 5 s; a pane that never reports (no layout) leaves the
connector at the 1920×1080 fallback, which the boot log records. wlcompositor
sizes its scanout from that mode and its placement rules are
edge-anchored (wlterm left, wlclock/wlpaint offsets from the right
edge), so wider panes spread the demo across the full width with no
black bars. The mode is fixed at boot — resizing the browser window
afterwards letterboxes rather than re-modes.

Because the mode is device pixels, a HiDPI pane gets a mode larger than
its CSS box, and nothing in the mode says which of the two it is.
wlcompositor takes the integer `wl_output` scale separately, as
`WLC_SCALE` (clamped 1–3) in its environment, and then keeps two grids: the mode sizes every
scanout, GBM bo, EGL surface and GL viewport, while the mode divided by
the scale is the logical grid clients lay out in. `wl_output.mode`
stays device pixels; `wl_output.scale`, `xdg_output`'s logical size and
`wp_fractional_scale`'s preference (scale × 120) all follow the scale.
A client that honours `wl_surface.set_buffer_scale` attaches a buffer
that covers its window 1:1 and blits without resampling; one that
ignores it is upscaled — soft, but correctly sized.

**The scale comes from the display's physical size.** The page reports
the pane's size twice: in device pixels (the mode) and as a physical size
in millimetres derived from its CSS box — CSS defines 96 px per inch, so
this is the browser's reference size, not a measured panel. The kernel
reports that size on the DRM connector (`mm_width`/`mm_height` from
`DRM_IOCTL_MODE_GETCONNECTOR`, which the page reports with the display
through `kernel_kms_report_display`), exactly where a real connector
carries its EDID size. Without
`WLC_SCALE`, wlcompositor derives its output scale from it the way
Hyprland's `auto` scale does: the mode's pixels per 96th of an inch,
rounded and clamped to 1–3. A 2× Retina pane gets scale 2 and a 1× pane
scale 1, and the boot log's `WLC_SCALE n source=connector` line says
which. A host with no display (Node) reports 0×0, which keeps scale 1.
The compositor still sends a 0×0 physical size in `wl_output.geometry`
(see foot below), so the DPI only reaches clients as the integer scale.

The desktop's own clients honour it, and none of them had to change to.
libwpkdraw carries the scale instead: `wpk_set_scale()` is a
process-wide setting that `wpk_surface_wrap()` and
`wpk_font_load_default()` capture at call time, every primitive
multiplies its logical coordinates by it, and glyphs are rasterized at
`px * scale` rather than magnified. Metrics — `wpk_text_width()`,
`wpk_font_ascent_px()` — stay logical, so an app's layout is untouched.
libkwl reads `wl_output.scale`, calls `wpk_set_scale()` before any
buffer or font exists, allocates its wl_shm buffers at
`logical × scale`, and sends `wl_surface.set_buffer_scale`. wlterm,
wlclock, wlpaint, klauncher and notify-send are sharp on a HiDPI pane
without a single changed coordinate. wlcompositor never calls
`wpk_set_scale()` — it composites in device pixels already — so its own
drawing multiplies by `g.scale` by hand instead. Its gradient wallpaper
(the fallback when a theme names no image) does that for the grid pitch,
the two font sizes and every text offset.

A third-party client learns the scale from `wl_surface.enter`, which
names the output the surface is on, and it makes that decision once —
before it draws. So the compositor sends the enter when a surface takes
a role (`xdg_surface.get_toplevel`, or a layer surface's first commit),
not when the surface maps. Map is a frame too late: the buffer being
mapped was already drawn at the wrong scale, and for a mako toast one
frame is the whole life of the surface. A client that binds `wl_output`
only after its surface has a role still gets the enter at map.

A layer-shell surface also renegotiates its size after that first
configure — mako recomputes its toast one pixel shorter once it knows
the scale — so every commit of a layer surface re-applies its
double-buffered shell state (size, anchor, margins, exclusive zone,
layer) and answers with a fresh configure when the resolved box moved.
Applying it only on the first commit left mako waiting forever for a
configure that never came, and the toast never appeared.

libkwl also caps an initial window at half the output's width and
three-fifths of its height, scaling both axes by the tighter ratio. A
toolkit client picks its initial size as a constant, and a constant
that suited a 2255×1080 desktop covers nearly all of a 1280×613 one;
the compositor clamps a floating window's position but not its size.
On a desktop roomy enough for the constant this changes nothing.
`host/test/wlcompositor-output-scale-smoke.test.ts` and
`host/test/mako-smoke.test.ts` gate the scaled path at `WLC_SCALE=2`.

The Omarchy themes paint gradient wallpapers for now. Each
`theme.conf` names its two gradient colours (`wallpaper_top`,
`wallpaper_bottom`), and the compositor draws the gradient at the
output's resolution. wlcompositor also supports image wallpapers: a
theme's `wallpaper = <file>` names a KWLP raw-pixel image, which it
centre-crops to the output's aspect and then scales
(`host/test/wlcompositor-theme-smoke.test.ts` covers it), but the shell
image does not ship any. **Short-term follow-up:** ship each theme's
real Omarchy background. The images must come from upstream as sourced
inputs (URL, sha256, license) and be converted to KWLP in the
`wayland-demo` package build. Previously the page decoded them at boot,
which does not exist once machines are declared by the image. Staged at
source resolution (capped at 3840 per axis), the six backgrounds cost
about 49 MB of VFS, so they belong in a lazy archive rather than the
eager image.

Interactions, all end-to-end through the compositor:

- **Typing** — `BrowserInputSource` writes keystrokes to `event0`;
  the compositor's libinput picks them up and routes them to the
  keyboard-focused window (wlterm, which echoes through the pty).
- **Window drags** — pressing a CSD titlebar triggers
  `xdg_toplevel.move`; the compositor grabs and the window tracks the
  pointer until release.
- **Drag-painting** — pointer strokes inside wlpaint's canvas paint
  through `wl_pointer` motion events.
- **Pointer** — the Modeset pane maps the host pointer absolutely
  onto the desktop (EV_REL peg-and-jump emulation into
  `event1`; the compositor coalesces each input batch into one repaint
  and treats the peg frame as position-only so the artifact never
  renders). The compositor draws **no software cursor**: the host
  pointer is already visible and mapped 1:1, so a sprite would sit
  exactly under it. The GPU worker's presenter letterboxes the desktop
  aspect-true, and pointers map to mode pixels through the rectangle it
  publishes in the pane's stats (slots 10 to 15).

Regression gates (skipped until `wayland-demo` launches grouped):
`apps/browser-demos/test/kandelo-wayland.spec.ts` (client connection, the `WLC_RENDERER gpu` marker proving GPU
compositing engaged, typing, window drag, drag-paint liveness via the
PAGE_FLIP counter, and flicker stability via canvas PNG-size
distribution) and the node-side twins under `host/test/wl*-smoke.test.ts`
(including `wldesktop-liveness-smoke.test.ts`).

### Browser desktop keys

The browser presets use **Alt (Option on Mac)** for window/workspace actions.
Cmd/Win and Ctrl have host/browser and application meanings; replacing one
with the other does not make a usable cross-platform desktop. These presets
avoid direct Alt+Space/Tab/F4, Alt+arrows and browser menu/address-bar chords.
They leave ordinary Ctrl application input and the desktop's explicit
clipboard routes intact. They do not remap evdev modifier identities.

Plain **Sway** runs its own Swaybar, including native clickable workspace
buttons. **Sway with SFWBar** is a separate `sway-sfwbar` profile. Both use
Alt+Return, Alt+1–0 and Alt+Shift+1–0 for terminals, workspaces and moving
windows, and Alt+H/J/K/L for directional focus. Alt+M enters Sway's native
Desktop command mode: release Alt, then Return opens a terminal, W/S/E
changes layout, F toggles fullscreen, V toggles floating, Space changes
focus mode, C reloads and Q asks to exit. R enters resize mode with H/J/K/L;
Return or Escape leaves it. Programs can be launched from the terminal.
The browser config declares its modifier before any bindings; setting it
only after including upstream would leave earlier Mod4 bindings unchanged.

**Labwc** uses Alt+Return for a terminal, Alt+J/K for next/previous window,
Alt+Shift+Q to close and Alt+Shift+E to exit. Its root menu remains available
by right-click. Hyprland-style and Omarchy shortcuts are described below.
Advanced users can select their own ordinary guest compositor config.

No modifier is guaranteed free under every OS, keyboard layout or user
shortcut setting. Real Windows shortcut delivery still needs qualification;
macOS headless browser checks do not establish it. Fullscreen alone does
not guarantee capture: Chrome's optional Keyboard Lock API requires API
fullscreen and permission, and captures only keys the OS allows. These
presets do not implement or claim a fullscreen/keyboard-lock control.
See [Chrome shortcuts](https://support.google.com/chrome/answer/157179?hl=en),
[Windows shortcuts](https://support.microsoft.com/en-us/accessibility/windows/keyboard-shortcuts-in-windows)
and [Keyboard Lock](https://developer.chrome.com/docs/capabilities/web-apis/keyboard-lock).

### Hyprland tiling demo

**Not in the shell image by default.** The Omarchy desktop below is the
same tiling compositor with a desktop shell on top, so the shell image
carries only that one; the `wayland-demo` package still builds the
Hyprland launcher (`hyprdesktop`) and its config
(`hyprland-wlcompositor.conf`) as runtime files for an image that wants
it. As packaged, the Hyprland tiling machine boots the same `wlcompositor`
binary as a Hyprland-class tiling window manager (the floating Wayland desktop
above is its default layout). The image declares one command,
`/usr/bin/hyprdesktop`, which starts the compositor with
`WLC_LAYOUT=dwindle` and the image's hyprland.conf-shaped
`/usr/share/kandelo/hyprland/wlcompositor.conf` (named by `WLC_CONFIG`),
waits for its socket, then starts three real clients — one `wlclock` and
two `wlterm` terminals. The foreground terminal's exit ends the desktop.

- **Dwindle tiling.** Every mapped window is retiled into gapped, borderless
  frames by recursively splitting the remaining region along its longer side
  (Hyprland's dwindle default), across nine 1-based workspaces.
- **Client-side resize (the crux).** The compositor composites each surface
  at its native buffer size — it does not scale a window to its tile — so
  tiling requires the *client* to resize. On each retile the compositor
  sends `xdg_toplevel.configure(w,h)`; the libkwl clients rebuild their
  `wl_shm` buffers to match and redraw (`wlclock` recomputes its dial,
  `wlterm` reflows its VT100 grid via `TIOCSWINSZ` + `SIGWINCH`, `wlpaint`
  reallocates its canvas so the toolbar + drawing area fill the whole tile
  instead of a fixed 640×420 corner). Floating clients ignore the initial
  `configure(0,0)`, so the floating Wayland desktop is unchanged.
- **Server-side decorations.** Under `dwindle` the compositor negotiates
  `SERVER_SIDE` decorations, so tiled windows have no titlebar (a floating
  layout keeps client-side CSD).
- **Keybinds.** Alt (Option on Mac) is the desktop modifier in the image's
  `wlcompositor.conf`. `Alt+Return` launches a terminal, `Alt+C` a clock,
  `Alt+P` a paint canvas and `Alt+Shift+Q` closes the focused window.
  `Alt+1..9` switches workspace; adding Shift moves the focused window.
  `Alt+J/K` cycles focus and `Alt+Shift+H/J/K/L` swaps neighbours left,
  down, up and right. Applications retain their ordinary Ctrl keys.
  These are real compositor bindings, not a host-side modifier translation.
- **New panes.** Each application has an ordinary `exec` binding. The
  compositor uses `posix_spawnp` to launch the actual executable, and its
  new client tiles into the layout. Paint is not started in the initial
  layout; `Alt+P` opens it. The compositor also exposes its `kwlctl` control
  socket for ordinary guest commands; see architecture.md.

See
[architecture.md](architecture.md#tiling-window-manager-wlc_layout-workspaces-kwlctl-keybinds).
The tiling paths are gated node-side by
`host/test/wlcompositor-{tiling,resize,kwlctl,keybind,decoration}-smoke.test.ts`
and in the browser through the Omarchy machine
(`apps/browser-demos/test/kandelo-omarchy.spec.ts`, including the
eight-window launch storm that guards the kernel's SCM_RIGHTS fd delivery).

### Omarchy desktop demo (retired from the default build)

The Omarchy-style desktop machine (`?vfs=<shell image>&profile=omarchy`)
is the tiling desktop above plus the shell that makes it a desktop: a
wallpaper, a status bar, a launcher, notifications, an on-screen display,
a lock screen, and themes. Omarchy is not a program but a set of files
layered over Hyprland, and Omarchy v4 folds its shell — what used to be
swaybg, Waybar, Walker, mako, SwayOSD, hyprlock and hypridle — into one
Quickshell QML process. This machine does the same: it is the same
`wlcompositor` binary with its own
`/usr/share/kandelo/omarchy/wlcompositor.conf`, `.desktop` entries under
`/usr/share/kandelo/applications`, the shell's QML under
`/usr/share/kandelo/quickshell`, and six themes under
`/usr/share/kandelo/themes`. All of it is image data: the `wayland-demo`
package builds it into `kandelo-desktop-data.zip`, which the shell image
registers as a verified lazy archive under `/usr/share/kandelo`. Its first
file read downloads the archive; later reads reuse it. The image declares
one command,
`/usr/bin/omarchydesktop`, which starts a `dbus-daemon` session bus
and the compositor, waits for both sockets and the compositor's Hyprland
IPC socket, then starts **Quickshell 0.3.2** on the image's `shell.qml`.
The launcher uses maker's private `/run/user/1000` for all three socket paths.

The desktop comes up bare: wallpaper and bar, no windows. As in Omarchy,
the diamond at the bar's far left opens the Omarchy menu on click, so the
launcher is reachable without a keyboard shortcut. The desktop draws no
cursor of its own, so the browser's pointer stays visible over it
(`hostPointer`). Every client is one the user opens, through the binds
below or the launcher. The demo stays alive on the compositor's own
process rather than on a foreground terminal.

The shell reaches the compositor three ways, each a protocol real Hyprland
serves: **hyprland-global-shortcuts-v1**, so a `bind = ALT, G,
global, quickshell:launcher` line in the compositor's config fires the
shortcut the shell registered under that name (the shell never sees the
key, only the press and release); the **Hyprland IPC** socket pair at
`$XDG_RUNTIME_DIR/hypr/wlcompositor/` — `j/`-prefixed JSON queries and the
`event>>data` stream — for workspaces, the focused window, `dispatch exec`
and `dispatch theme`; and **ext-session-lock-v1** and
**ext-idle-notify-v1** for the lock screen and the idle monitor. The
QML engine renders through the scenegraph's software adaptation
(`QT_QUICK_BACKEND=software`, which `omarchydesktop` exports to the whole
desktop), and every window of the shell is a wlr-layer-shell surface.

- **The wallpaper.** A background-layer surface painting the theme's
  gradient, with the keybind hints, over the compositor's own wallpaper
  (`Wallpaper.qml`). It is swaybg's place: a client, not the compositor,
  owns what the desktop shows behind the windows.
- **The bar.** A top-layer surface anchored across the top with an
  exclusive zone, so the windows tile *under* it rather than behind it
  (`Bar.qml`). The Omarchy diamond, five workspaces (the focused one in
  the accent colour, occupied ones in the foreground colour), the clock,
  and the focused window's title. Workspaces and the title come from the
  `Hyprland` singleton of Quickshell's Hyprland module, which reads
  `j/monitors`, `j/workspaces` and `j/clients` from the request socket and
  follows `workspacev2`, `openwindow`, `activewindowv2` and the rest on
  the event socket — exactly as it would under Hyprland.
- **Notifications.** The shell's `NotificationServer` owns
  `org.freedesktop.Notifications` on the `dbus-daemon` session bus
  (`Notifications.qml`), through QtDBus linked against the registry's
  `libdbus`. A theme switch reaches `notify-send` through the config's
  `notify =` hook — a real `org.freedesktop.Notifications.Notify` call
  over the bus, which the shell renders as a card in the top-right corner
  that expires after five seconds or on click. The bus address
  (`DBUS_SESSION_BUS_ADDRESS`) is in every desktop process's
  environment, so `notify-send` also works from any terminal.
- **The launcher.** `Alt+G` opens the launcher (`Launcher.qml`), an
  overlay-layer surface that takes the keyboard exclusively — so what you
  type filters its list instead of reaching the terminal underneath. Type
  to narrow, `Up`/`Down` to move, `Enter` to launch (`dispatch exec` over
  the Hyprland IPC: the compositor spawns it and it tiles in), `Esc` to
  dismiss. Entries are the `.desktop` files under
  `/usr/share/kandelo/applications`, read by Quickshell's `DesktopEntries`
  from `XDG_DATA_DIRS`. The registry offers real software from the shell
  image alongside the demo clients: Vim, NetHack and Nano run unmodified
  inside foot (their binaries lazy-fetch from the image's archives on
  first launch), as does the terminal `Alt+Return` opens. foot rather
  than `wlterm`: `wlterm` advertises `TERM=vt100` but does not implement
  the VT100 line-drawing character set, so curses borders come out as
  letters. foot is stock upstream foot 1.17.2, a Wayland client of its own
  on the ported font stack — freetype/fontconfig/fcft rasterizing the
  image's Inconsolata through `/usr/share/kandelo/fonts/fonts.conf`
  (`FONTCONFIG_FILE`) — not a `wlterm` wrapper (see
  [architecture.md](architecture.md#stock-upstream-clients-foot--the-font-stack)).
  The Theme Gallery entry is a Qt client: a `QRasterWindow` from the
  `qtgallery` package, painting one card per installed theme — each a
  miniature desktop rendered from that theme's own `theme.conf` palette —
  through QtGui's raster engine and the wayland QPA plugin onto `wl_shm`,
  antialiased where the wpkdraw clients are not. Clicking a card (or
  arrows + Enter) writes `dispatch theme <name>` to the compositor's
  kwlctl socket, and the whole desktop restyles. It reads the same
  `/usr/share/kandelo/fonts/fonts.conf`, which aliases `sans-serif`
  alongside `monospace` to the image's Inconsolata for it. `Esc` or `Q`
  closes it.
- **The menu.** `Alt+M` opens the Omarchy menu — the same
  launcher at its root level (Apps, Theme). `Enter` descends; the Theme
  submenu lists the installed themes and `Enter` switches live. `Esc` in a
  submenu goes back to the root; `Esc` at the root dismisses.
- **The on-screen display.** A short-lived pill above the bottom edge
  (`Osd.qml`) names what just changed — the theme, on a switch. SwayOSD's
  volume, brightness and caps-lock triggers have no source on this
  machine: the kernel exposes no mixer or backlight, and the compositor
  reports no lock-key state.
- **The lock screen.** `Alt+X` locks the session (`LockScreen.qml`)
  through ext-session-lock: the compositor blanks the output, renders only
  the lock surface (the clock, the user, a password field), gives it the
  keyboard, and sends `locked` once a blanked frame has flipped. The
  password goes to `login -c maker`, the image's own credential check
  against `/etc/shadow` (the demo user's password is the one the login
  machine documents); on success the shell sends `unlock_and_destroy` and
  the desktop returns, otherwise the field clears and the session stays
  locked. If the shell dies while locked, the compositor keeps the session
  locked, as the protocol requires. An `IdleMonitor` on ext-idle-notify
  locks the session after ten minutes without input — hypridle's job.
  hyprlock authenticates through PAM; there is no PAM here, and `login -c`
  is the same `crypt(3)` check the image's login program runs.
- **Themes.** `Alt+Shift+Y` cycles Tokyo Night, Catppuccin, Gruvbox,
  Nord, Everforest and Rosé Pine. One palette file drives the whole
  desktop at once: the compositor's window borders, gaps and wallpaper,
  and everything the shell draws. The compositor emits `theme>><name>` on
  its event socket, the shell re-reads that theme's `theme.conf`
  (`Theme.qml`), and its wallpaper, bar, launcher, cards and lock screen
  take the new palette; the `notify =` hook runs `notify-send`, so the
  switch also shows as a notification. The themes paint gradient
  wallpapers; their real Omarchy backgrounds are a short-term follow-up
  (see the wallpaper note in the Wayland section above).
- **The rest of the keybinds:** `Alt+Return` opens a terminal, `Alt+C` a
  clock and `Alt+P` a paint canvas; `Alt+Shift+Q` closes the focused window.
  `Alt+1..9` switches workspace and `Alt+Shift+1..9` moves the focused window
  there. `Alt+J/K` cycles focus; `Alt+Shift+H/J/K/L` swaps neighbours left,
  down, up and right. Ctrl remains application input. Tiled windows receive
  xdg-shell's `tiled_*` states, so clients such as SDL and ScummVM use their
  actual tile size rather than retaining a floating window size.
- **Copy and paste inside the desktop.** The compositor keeps a real
  Wayland clipboard, so text copied in one window pastes in another.
  Omarchy's universal-clipboard binds are in the image: `Super+C` copies,
  `Super+V` pastes, `Super+X` cuts and `Super+A` selects all. Each sends
  the focused window the application's own shortcut — `Ctrl+C`/`Ctrl+V`,
  or `Ctrl+Shift+C`/`Ctrl+Shift+V` for a window tagged `terminal` (foot,
  by its app id, through the same window rule Omarchy uses). On macOS
  these are `Cmd+C`/`Cmd+V`/`Cmd+X`/`Cmd+A`: Cmd reaches the desktop as
  Super, and the page keeps those four keys from the browser. Only `V` is
  also bound on `Ctrl`, so `Ctrl+V` pastes on Windows and Linux too. That
  costs a terminal its literal-next key (`^V`); `Ctrl+C` is deliberately
  not bound, so it still sends SIGINT. The chords Linux and Windows users
  expect are bound too: `Shift+Insert` pastes and `Ctrl+Insert` copies,
  routed by the same terminal tag. In foot, select text with the mouse,
  then `Cmd+C`, `Ctrl+Shift+C` or `Ctrl+Insert`, and paste with `Cmd+V`,
  `Ctrl+V`, `Ctrl+Shift+V` or `Shift+Insert`. Today foot is the only client on this desktop that reads the
  clipboard; the Quickshell shell and the Qt gallery take no pasted
  text.
- **Paste from your own clipboard.** Text copied anywhere on your
  computer pastes into the desktop with the same chord: `Cmd+V` on macOS,
  `Ctrl+V`, `Ctrl+Shift+V` or `Shift+Insert` elsewhere. The page lets the browser's own paste happen, hands
  the text to the machine (through `/dev/kandelo/clipboard` to `kclipd`,
  which makes it the desktop's selection), and only then delivers the
  chord, so the focused window pastes the new text; keys typed meanwhile
  wait behind it. Line endings are converted to LF. The browser never
  asks for clipboard permission, because the text comes from the paste
  you made, and the page reads the clipboard only then. If the text
  cannot be delivered — no agent running, over 1 MiB, or no answer within
  two seconds — a toast in the desktop pane says why, and the chord and
  the keys typed while it was pending are discarded rather than typed
  into the window. Pasting the same host text twice in a row pastes the
  desktop's current selection instead, so a copy made inside the desktop
  since then is kept.
- **Copy to your own clipboard.** A copy chord over the desktop —
  `Cmd+C`/`Cmd+X` on macOS; `Ctrl+Shift+C`, `Ctrl+Insert`, `Ctrl+C` or
  `Ctrl+X` elsewhere — puts what the focused window copies on your
  computer's clipboard. The page starts the clipboard write on the
  chord's keydown and waits up to two seconds for the desktop's new
  selection (reported by `kclipd`); if nothing is copied in that time —
  `Ctrl+C` in a terminal is SIGINT, not copy — your clipboard keeps what
  it had. Only copies made with one of these chords reach your clipboard:
  a copy made from a menu with the mouse stays inside the desktop, and so
  the earlier catch remains for it (copying X on the host, Y from a menu
  in the desktop, then X on the host again pastes Y). Chrome may reserve
  `Ctrl+Shift+C` for its developer tools when they are open; use
  `Ctrl+Insert` then. The write uses a `ClipboardItem` whose text is a
  promise, created during the keydown, because the text arrives after the
  gesture; browsers without `ClipboardItem` fall back to `writeText` once
  the text arrives, which a browser may refuse outside the gesture (the
  Internals log says so). Automated tests cover Chromium; other engines
  are verified by hand.

polkit-gnome has no counterpart here: the machine runs no polkit, so
there is no authentication agent to replace.

#### What is not real yet (deferred work)

The Omarchy machine is an honest imitation in two places, and the gaps
visitors notice come from them. They are recorded here as near-term
follow-ups, not as the end state.

- **The compositor is Kandelo's `wlcompositor`, not Hyprland.** It
  implements the subset of Hyprland the desktop needs — dwindle tiling,
  workspaces, a config-driven bind table, a hyprctl-shaped IPC socket
  that Quickshell's Hyprland module talks to, and the global-shortcut,
  session-lock and idle-notify protocols the shell needs — and every
  behaviour it lacks
  is behaviour real Hyprland has (popups and tooltips, window swapping
  beyond `swapwindow`, animations, the full dispatcher set). **Deferred:
  port real Hyprland.** It needs platform work first: Hyprland renders
  only with OpenGL ES 3 through its `aquamarine` backend, and Kandelo's
  GL driver is ES 2.0 only. (aquamarine also
  expects an EDID blob from the kernel's connector, which the connector
  now reports.) The device side is in
  place: the kernel reports KMS properties and the primary plane, `/sys`
  describes the card and the input devices, and upstream libseat and
  libudev-zero use them. Kandelo's EGL imports dmabufs as EGLImages, and
  upstream wlroots renders with its GLES2 renderer under cage in the
  browser's `cage` machine (see "Wayland kiosk compositor" in
  `docs/architecture.md`). cage hosts one application, not a desktop.
  The dependency graph, each platform gap and a build order are in
  `docs/plans/2026-09-30-real-hyprland-port-inventory.md`.
- **The shell is this repository's QML, not Omarchy's.** Omarchy v4's
  Quickshell configuration is written against real Hyprland and against
  services this machine does not run (PipeWire, UPower, NetworkManager,
  Bluetooth, the system tray). The shell in
  `packages/registry/wayland-demo/desktops/data/quickshell/` plays the
  same roles — wallpaper, bar, launcher and menu, notifications, OSD,
  lock screen, idle monitor — on the same protocols and the same
  Quickshell modules, but it is Kandelo's own configuration. **Deferred:**
  run Omarchy's shell files themselves, once the Hyprland port and the
  services they read exist.

Smaller gaps, each a follow-up:

- **Clipboard gaps.** Copies made without a copy chord (from a menu)
  stay inside the desktop. Touch devices cannot copy or paste between the
  desktop and the host: iOS and iPadOS have no paste chord, and selecting
  text and using the system copy menu is future work in
  `docs/superpowers/specs/2026-10-01-omarchy-clipboard-paste-design.md`.
  Also missing: the clipboard manager Omarchy opens on `Super+Ctrl+V`,
  drag-and-drop, the primary (middle-click) selection, and text formats
  other than plain text.
- **No `xdg_popup`**, so tooltips and menus are refused:
  `xdg_surface.get_popup` is a protocol error for the requesting client
  (its positioner is a real object, so the refusal never takes the
  compositor down). Popup support is a follow-up.
- **Super needs fullscreen keyboard lock.** Omarchy binds everything on
  Super; browsers keep Cmd/Win (Cmd+W closes the tab), so every bind is
  mirrored on Ctrl, which shadows terminal keys such as Ctrl+W. Chromium's
  Keyboard Lock API would let a fullscreen pane receive the real Super
  bindings; Safari and Firefox lack it.
- **`wlterm` advertises `TERM=vt100` without the VT100 line-drawing
  set**, so curses borders print as letters in it (the desktop's
  terminal entries use foot, which has it).
- **xkb data is fetched on first use**: the shell image registers the
  `xkeyboard-config` package's rules at `/usr/share/X11/xkb` as a verified
  lazy archive, so the first keymap compiled from names (a compositor's,
  or GTK's default before the compositor's keymap arrives) downloads it.
  A shell that never starts a desktop never fetches it.
- **NetHack's curses interface does not redraw at its intro prompt after
  a resize** (upstream behaviour; the resize itself reaches it — `Ctrl+R`
  redraws).
- **Theme wallpapers are gradients** (see the Wayland section).

#### Quickshell QML limits

One host cost bounds Quickshell in the browser: compiled wasm code.
`quickshell.wasm` is 82 MB (82,203,777 bytes: a MinSizeRel build with the
QtDBus, Hyprland, session-lock and socket modules the shell uses) and
Chromium compiles it to hundreds of MB of machine code, on top of the
running desktop (compositor, qtgallery, foot, dbus-daemon). An earlier
version of this section said every Web Worker compiles its own copy
because isolates do not share a posted module's code. Measurement does
not support that: one `WebAssembly.Module` posted to several workers
shares its machine code in V8 and JavaScriptCore, and only a separate
compilation of the same bytes makes another copy (see
[architecture.md](architecture.md#compiled-module-sharing)). The kernel
worker compiles each distinct program once while a copy is alive and posts
that module to every process and thread worker that runs it. A guest
pthread runs the thread-patched variant of the program's bytes, which is a
second module: compiled once per program, then shared by every thread of
every process running those bytes.

Two facts about this cost were established by measurement on the earlier
single-panel shells, and they still decide what a shell may do:

- It is **not** a guest leak. The guest process holds a flat ~55 MB
  through a 50/s repaint storm on the Node host; only the browser tab's
  native memory grows.
- The **worker count multiplies** the cost, and the **QML content decides
  the per-worker amount**. More workers move the whole tab up (before the
  thread cuts below, 13→17 workers moved the tab from ~4 GB to its ~10 GB
  ceiling). Independently, a content-heavy shell compiles more cold Qt/ICU
  code in every worker: a nested-item panel with localized
  `Qt.formatDateTime` name fields (`dddd`, `MMMM`) mapped at ~9 GB where
  a single-item numeric shell settled at ~5 GB with the same worker count.
  Both the worker count and the shell content are real; neither alone is
  the whole story.

The port keeps every helper thread of a Qt client on the main thread, so
the shell process is one worker and one compiled copy:

- **No Qt helper threads.** The QML type loader runs synchronously
  (`FEATURE_qml_type_loader_thread=OFF` in `build-qtdeclarative.sh`, Qt's
  own single-threaded wasm shape), Quickshell's logger runs on the main
  thread (`packages/registry/quickshell/src/on-thread-logger-on-wasm.patch`),
  the Wayland QPA pumps the display fd from a `QSocketNotifier` on the
  main loop instead of its two reader threads
  (`packages/registry/qtbase/src/wayland-fd-notifier-on-wasm.patch`), and
  QtDBus's connection manager lives on the main thread, its blocking
  queued calls made direct and `waitForFinished` blocking in libdbus
  (`packages/registry/qtbase/src/dbus-manager-on-thread-on-wasm.patch`).
  The scene graph renders in software on the main thread
  (`QT_QUICK_BACKEND=software`, set by `omarchydesktop`).

- **No thread-pool work from the shell.** `Theme.qml` reads theme files
  with `FileView { blockAllReads: true }`: an asynchronous read runs on
  Qt's thread pool, and `blockLoading` only blocks the first read.
  Quickshell's desktop-entry index scans synchronously at start; only a
  rescan after a change under an `applications/` directory uses the pool,
  and nothing on the machine writes there while the desktop runs.

- **A watcher that actually fires.** The kernel used to stub
  `inotify_init` with a fake-success fd that never delivered events,
  which silently disabled the file watching Qt's `QFileSystemWatcher`
  (and glib's `GFileMonitor`) rely on — both only fall back to their
  polling engines when `inotify_init` *fails*. The stubs now return
  `ENOSYS` and the pollers work everywhere.

Measured with the shell in
`packages/registry/wayland-demo/desktops/data/quickshell/` — wallpaper,
a bar with five workspaces, the window title and a numeric clock, the
launcher and menu, notification cards, the OSD and the lock screen —
through the full gate list of `kandelo-omarchy.spec.ts`, which also
runs qtgallery and three foot terminals beside the shell. The figures
are the peak resident size of the page's content process, sampled every
5 s on macOS:

| Engine | Content process | Peak resident size |
|---|---|---|
| Chromium | renderer | 5.2 GB |
| Firefox | content process | 5.1 GB |
| WebKit | WebContent | 7.1 GB |

Two things still bound what a shell may do:

- **Content-heavy shells.** A panel with nested items, a localized
  `Qt.formatDateTime` name field (`dddd`, `ddd`, `MMMM`, `MMM`), or
  `font.bold` (synthesized, since the image ships only a regular
  Inconsolata face) compiles extra cold code in the shell's worker. The
  bar keeps numeric date fields and the regular weight.
- **Any thread.** A `pthread_create` from Quickshell — a helper thread
  re-enabled, an asynchronous `FileView` read, a desktop-entry rescan —
  costs a compiled copy on Chromium and WebKit and does not fit on
  Firefox at all (next section).

The compositor reports `KBD_FOCUS layer=<namespace>` only after mapping a
keyboard-interactive layer and sending its keyboard enter event. Launcher
automation waits for that focus marker before typing; Quickshell's own
`LAUNCHER_READY` reports a queued commit and can precede keyboard ownership.
Repeated desktop automation also scopes window focus to the PID in its
latest `KWLCTL_EXEC` record and waits for that client's exit before
launching another window. Older focus and tile records remain in terminal
history and do not establish that a new window is ready to receive input.

Lock-screen automation also waits for `LOCK_INPUT_READY`, emitted when
Qt assigns active focus to the lock's keyboard input item. The compositor's
`LOCK_SURFACE` reports mapping and can precede that client-side transition;
typing immediately on mapping can arrive before the item handles keys.
Both host and browser acceptance checks retain the wrong-password rejection
and locked-session assertions after this readiness gate.

#### Firefox executable-code limit

SpiderMonkey reserves one fixed 2 GiB region per content process for all
JIT and wasm compiled code (`MaxCodeBytesPerProcess`), shared by every
worker on the page. Compiled wasm code is several times the module's
size, so the region holds one compiled copy of `quickshell.wasm` next to
the rest of the desktop, and not two: the first `pthread_create` in
Quickshell compiles the thread-patched module as a second full copy (once
per program; later threads reuse it), the compile
throws SpiderMonkey's `InternalError: out of memory`, Qt logs
`QThread::start: Thread creation error`, and the surface that thread was
for never maps. This is an engine limit, not a memory shortage — the
process RSS stays far below the machine's capacity when it hits. Chromium
and WebKit have no fixed per-process code cap.

The thread cuts above are what make the desktop fit. The shell process
creates no thread, so the region holds one copy of it, and the Omarchy
spec runs every gate — bar, launcher, Qt gallery, theme switch,
notifications, menu, workspace switch, lock and unlock — on Firefox as
on Chromium (`kandelo-omarchy.spec.ts`, `--project=firefox`, both
tests, run by hand: CI runs the spec on Chromium only). The content
process peaked at 5.1 GB resident during that run.

The spec reads only the terminal rows on screen, and a theme switch
prints more lines than the terminal has rows: the compositor retiles on
every layer-surface commit, even when the work area is unchanged, and a
switch re-commits every shell layer. The launcher's `LAUNCHER_THEME`
line can scroll off between two polls, which one Firefox run in three
hit. The gap is in the spec's observation, not the shell; retiling only
when the work area changes is the compositor follow-up that closes it.

WebKit passes the desktop test and fails the launch-storm test: after
the eight `CTRL+K` launches the machine stops presenting frames (the
Modeset badge's flip count freezes) and the terminal never repaints,
while the page itself still answers. It happens only when the test reads
the terminal every 100 ms during the storm, which is what `expect.poll`
does; a hand-run probe that sends the same eight launches and reads the
terminal every 5 s reaches `TILE n=8` in 5 s, and one launch under
100 ms reads is fine. Chromium and Firefox run the same storm under the same polling
and pass. The cause is not traced; it is a WebKit host interaction, not
a shell or compositor behaviour, and it is open.

See
[architecture.md](architecture.md#desktop-shell-zwlr_layer_shell_v1-kbar-klauncher-themes).
Gated node-side by
`host/test/wlcompositor-{layer-shell,theme,shell-protocols}-smoke.test.ts`,
`host/test/quickshell-shell-smoke.test.ts` and in the browser by
`apps/browser-demos/test/kandelo-omarchy.spec.ts`.

Run the browser app: `cd apps/browser-demos && npm run dev`, then open
`http://127.0.0.1:5401/`.

For a manual OSS playback check after changing the port, first run
`./run.sh clean fbdoom && ./run.sh build fbdoom` so an ignored local artifact
from an older package revision cannot be reused. Then run `./run.sh browser`,
select the fbDOOM demo, and click the framebuffer to satisfy the browser's
audio-activation requirement. The title-screen music checks the software OPL
path; starting a game and firing the pistol checks mixed sound effects. Quit
through DOOM's menu to exercise the normal `/dev/dsp` drain-and-close path.
Replacing a managed DOOM activity sends `SIGTERM`. DOOM returns through its
normal cleanup callbacks and resets its own OSS stream so a suspended sink
cannot retain the device while the replacement program opens it.

The SDL2 OSS backend checks for shutdown while waiting for device capacity.
It gives queued samples time to play before resetting a stalled stream at
close. The `sdl-dsp-test` package and host audio integration suite exercise
the SDL2 and SDL3 `dsp` backends. The suite also runs SDL_mixer 2.8.2's
unmodified `playwave` example
against deterministic WAVs and compares the Node sink's consumed PCM exactly.
Browser output remains a manual audible check because the production
AudioWorklet intentionally exposes transport cursors, not rendered samples.

### ScummVM demo

The ScummVM machine (`?vfs=<shell image>&profile=scummvm`) runs unmodified
upstream ScummVM fullscreen on `/dev/dri/card0`: SDL2's
KMSDRM backend takes DRM master and renders GLES2 straight to the display,
and audio goes through OSS on `/dev/dsp`. It is a kgpu display machine
(Rust GPU slice 6): its GL is the Rust driver, so the engine runs as a
memory-group program. Since slice 7 Task 9 that is the plugin build:
`/usr/bin/scummvm` and `/usr/bin/scummvm-play`, with each engine plugin
loaded through its grouped variant (below). The program
(`/usr/libexec/scummvm`), its plugins, their grouped variants and the data
the package declares as runtime files (themes, icons and fonts, and the
engine data files Dráscula, Lure, Queen, Sky, God of Thunder and WAGE read
at startup, under `/usr/share/scummvm`) are lazy files in the shell image,
fetched on first use. Every computer is a kgpu display machine (the Rust
GPU switch), so the shared game importer starts ScummVM wherever a game
is dropped. A game zip dropped on the ScummVM computer is detected, the
launcher is stopped, and a terminal opens running `scummvm` on the game;
its request names the KMS display (`kandelo-page-terminal --display=kms`),
so the page starts it grouped. A SCUMM game dropped on any other computer
starts the same way. A drop that also holds DOS content or ROMs, or that
is a ZIP, opens the game picker, which lists every game it found.
**Load game data** in the display's dock sends a zip through the same
importer; the browser tests drive it only with an archive that is not a
game (saved to Downloads, launcher left running), not with a game. Adding
a game from inside ScummVM's own launcher was not tried.

Each of the package's engines is a separate plugin, `/usr/lib/scummvm/lib<engine>.so`, and
also a lazy file: the SCUMM engine (with its `scumm-7-8` sub-engine) plus
the engine of every freeware game below (Sky, Drascula, DreamWeb, Queen,
God of Thunder, Griffon, Lure, ADL, Parallaction, CGE, CGE2, SLUDGE and
WAGE). ScummVM's own plugin support loads them with `dlopen` in its
"uncached" mode, opening only the one engine a game needs, by engine id
(`sky` → `libsky.so`). Game detection stays in the program, so the launcher
recognizes every game without loading an engine. A machine therefore
downloads the program plus the one engine of the game it plays. SDL2's
`SDL_LoadObject` is the real loader (the `sdl2` package builds with
`--enable-loadso`), and the program links with `--export-all` so a plugin
resolves every function it imports against it; the package build fails if
any plugin import has no export to bind to. A grouped process loads each
plugin through the translated variant the package build derives for it
(`lib/scummvm/lib<engine>-shared.zip`, installed at
`/usr/libexec/kandelo/memory-group/<sha256 of the plugin>/`; see
[side modules](shared-memory-groups.md#side-modules)).
The command (`/usr/bin/scummvm`) is a small wrapper in the image that:

- names SDL's video and audio backends in the environment. SDL finds the
  kernel's keyboard and pointer through libudev-zero's `libudev.so.1`,
  which the image installs for SDL programs (the `sdl2` package README).
- seeds `~/scummvm.ini` on first launch. ScummVM rewrites its config
  whenever the user adds a game, so it lives in the writable home rather
  than in image content. `gui_scale` stays at ScummVM's default of 100%;
  that key is the user's own multiplier. The display's factor comes from
  SDL: ScummVM sizes its launcher by `SDL_GetDisplayDPI` (its reference
  is 90 dpi, clamped to 1x-4x), and SDL derives the DPI from the
  connector's physical size, which the kernel reports from the pane. SDL2's
  KMSDRM backend has no DPI query upstream, so the `sdl2` package adds
  one (`patches/0002-kmsdrm-display-dpi-from-connector.patch`). On a
  display at twice the reference density the launcher is drawn at about
  twice the size. Game graphics always scale to the display.

The display's dock offers the freeware games the ScummVM project
distributes: **Play a freeware game** opens a menu of them with each
download's size. The rights holders made these
games freeware (Beneath a Steel Sky's licence, the `readme.txt` inside its
archive and kept beside the data, allows free redistribution as long as
that readme and the copyright notices stay intact). Two catalog games are
listed but disabled, with the reason: Broken Sword 2.5 needs Theora video
and Lua, which the build leaves out, and its 859 MB archive does not fit
the machine's filesystem; Helga Deep in Trouble needs the Wintermute
engine's JPEG support.

The catalog is image content.
`packages/registry/shell/scummvm-freeware-games.json` lists each game's
archive URL on `downloads.scummvm.org`, its size, and the SHA-256 the
ScummVM project publishes beside it; the image builder writes it to
`/usr/share/scummvm-play/games.tsv`, and fails if the ScummVM
profile's dock menu does not list exactly its games. Each button and menu
entry is a `dockActions` command: it ends the running ScummVM (the
framebuffer pane signals the `/dev/fb0` owner, described below), then runs
`/usr/bin/scummvm-play <game>` in the machine's shell. That script
downloads the archive with the machine's own `curl` — in the browser that
goes through the CORS proxy described below, because the site grants no CORS
— reporting a percentage against the catalog size (the guest receives
downloads as chunked responses, so `curl` never learns the total), starts
with one request for smaller archives or 32 MiB ranges above the proxy's 100
MiB response limit. If any request fails, it switches to 16 MiB ranges with
up to three attempts per range. Completed ranges stay downloaded; an
incomplete attempt is discarded before retrying. If the server ignores
ranges on a smaller archive, it retries the full request. It then checks the
SHA-256, unzips into `/var/games/scummvm/<game>`, and deletes the
archive. ScummVM's own `--add --recursive` then finds the game and records
it as a launcher target, and the script starts that target; a collection
(the WAGE games) opens the launcher instead. A failed download or a digest
mismatch stops there with a message in the machine's terminal; nothing is
started from unverified data. `scummvm-play --list` prints the catalog in
the terminal. A game stays unpacked for the rest of the session, so choosing
it again starts it without downloading; nothing persists across a reboot.
Since the computer became a kgpu display machine (Rust GPU slice 6), this
path has run end to end for the smallest catalog game, Mystery House, on
Firefox, Chromium and WebKit (`kandelo-scummvm.spec.ts`, partial image);
the other games were not run on the display machine.

No other game ships with the machine: no Kandelo package carries a commercial
SCUMM title. Sending a `.zip` to the machine (**Load game data** in the
display's dock, or a drop) hands it to the game importer, which detects
the game and starts it on `scummvm`, as described above. The pointer is a real absolute device (`/dev/input/event1`
reports `EV_ABS` positions), and the browser hides its own cursor over the
display because ScummVM draws one.

The Omarchy application launcher also offers Pong, Snake, Breakout,
Asteroids, BYTEPATH, and SNKRX. These run as native LÖVE OpenGL windows
through SDL2's Wayland/EGL backend. The compositor retains DRM master and
physical input ownership; the games receive surface-local pointer and
keyboard events, output-scale-aware drawable sizes, focus, resize, and close
events. The four core examples letterbox their playfield, and BYTEPATH and
SNKRX update their canvas/pointer scales on resize. Game files download
lazily when launched. The LÖVE audio source now mixes static Vorbis/WAV effects
and streamed Vorbis music through SDL2's OSS driver on `/dev/dsp`, including
pitch, volume, looping, and independent clones. Core games have generated
sound effects and an M-key mute toggle; BYTEPATH and SNKRX use upstream audio.
The wasm32 package and shell image have been rebuilt. Headless browser tests
check nonzero audio output from all six games, source controls and streaming,
pointer tracking, and repeated machine switching in Chromium, Firefox, and
Playwright WebKit. They require no desktop-control permission. The full native
Safari repeated-switch follow-up remains incomplete. Audio-only programs can
disable both graphics and window modules through `conf.lua` and use Node's
paced headless audio sink; graphical games require an OpenGL ES context that
Node does not provide. Older binaries may still be silent. Browser playback
requires user activation. SDL2 KMSDRM has no system cursor themes; SNKRX keeps the
default pointer when its optional hand cursor is unavailable. Cursor sizing
on high-density displays remains deferred to compositor work.
See `packages/registry/love/README.md` for its compatibility boundaries.

The same wrapper runs ScummVM on the Omarchy desktop, from the launcher or
as `scummvm` in a terminal. When a compositor socket exists
(`$XDG_RUNTIME_DIR/$WAYLAND_DISPLAY`) the wrapper leaves SDL to pick its
Wayland backend, and ScummVM runs as a GL client in a tile. It is told
it is tiled (xdg-shell's `tiled_*` states), so it takes the tile's size,
and its GL buffer is reallocated to that size (the `libwayland-egl` resize
path in [architecture.md](architecture.md#drmkms-devdricard0-devdrirenderd128)).
Its launcher scales with the display there too: the compositor reports
the connector's physical size in `wl_output.geometry`, and SDL's Wayland
backend derives the DPI from it.

Gated in the browser by `apps/browser-demos/test/kandelo-scummvm.spec.ts`
(the GUI data reaches the guest, the config is writable, an upload is
extracted where the launcher browses, and the freeware menu lists the
catalog with its unrunnable games disabled; tagged `@slow`, since they
download through the proxy, the Steel Sky action and a menu entry each
replace the running ScummVM with their game on its engine plugin). The Wayland path is gated by
`apps/browser-demos/test/kandelo-omarchy.spec.ts`: ScummVM launched from
the launcher is tiled, drawn by the GPU path, and commits a buffer of its
tile's size. Pointer input and the launcher's size on a HiDPI display are
checked by hand (Chromium at a device scale factor of 2), because
Playwright's emulated device scale does not change the size the pane
reports.

### DOSBox Pure interpreter package

The `dosbox-pure` registry package runs DOS x86 programs inside an
ordinary Kandelo Wasm process, using the core's interpreter. Its small
libretro frontend uses `/dev/fb0`, `/dev/dsp`, terminal or evdev keyboard
input, `/dev/input/mice`, and ordinary VFS files on both hosts. It is
included lazily in the browser shell image, with `/usr/bin/dos-play`.
Run `dos-play --list`, then `dos-play dosdefender`, `dos-play vitetris`
or `dos-play anarch`. These freely licensed demos download on demand;
the launcher verifies exact sizes and SHA-256 hashes before unpacking,
preserves upstream notices, and reuses the installed copy on later runs.
DOS Defender is pinned to 1.0.1, which retains mouse input; 1.1 requires
gamepad support that this frontend does not provide. There is no separate
DOS gallery profile. The base shell's **Activities → Apps & Tools → DOS games**
starts `dos-play keen1`: Commander Keen 1's complete Apogee shareware episode.
The **Choose game** dock menu switches among Keen and the three freely licensed
demos, and **Load game** imports local files. The original Keen `VENDOR.DOC`,
game files and ordering information stay intact; paid episodes are user-supplied.
Keen's data is downloaded on demand and is absent from the shell image and
package archives. See the [demo walkthrough and distribution notes](../packages/registry/dosbox-pure/README.md#commander-keen-distribution).

Installed demos and their DOS writes live under
`$XDG_DATA_HOME/dos-play` (default `$HOME/.local/share/dos-play`).
`dos-play ./GAME.EXE` or `dos-play /path/to/game.zip` starts local content.
The launcher passes additional arguments through to DOSBox Pure.
Downloaded catalog ZIPs are extracted only after verification; local ZIPs
are opened by the emulator itself.

The base shell's shared exchange handler unpacks dropped ZIPs and inspects
their contents alongside dropped executables, ROMs and directories. It checks
DOS headers, uses `retro-run --identify` for console ROMs and runs ScummVM's
own recursive detector. Windows PE/NE executables are excluded from DOS
launch. One clear match opens an ordinary terminal with its launch command;
multiple games, mixed runtimes, raw COM/BAT files and uncertain LE/LX files
open a terminal picker. Selecting a game uses the normal display handoff.
`game-play DIRECTORY|ZIP` provides the same inspection from a terminal.
Without an external terminal consumer, Node exchange imports retain their
files and report the command to run. The command-line picker can execute the
chosen game in its current terminal.

Imports, original ZIPs, unpacked data and detection configurations are kept
under `$XDG_DATA_HOME/kandelo/game-imports`, defaulting to
`$HOME/.local/share/kandelo/game-imports`. Raw-ROM-only drops retain their
existing `~/roms` behavior. Unknown archives are saved unchanged to
`~/Downloads`; rejected archives report the failure and use the ordinary
save handler for the original input. Stored/deflated single-disk ZIPs are
bounded to 1,024 entries, 16 path levels and 512 MiB of retained plus unpacked
data. Unsafe paths, links, conflicting names, encrypted and ZIP64 archives are
refused. Nested archives inside an extracted ZIP remain data. The shared
handler replaces the old extension-only ScummVM ZIP rule. See the
[package guide](../packages/registry/dosbox-pure/README.md#drag-and-drop-in-the-base-shell)
for the guest command and persistence details.

ZIP writes are stored in per-user save overlays. They are durable only
when their containing machine is saved. The frontend does not expose
save-state controls, gamepads, accelerated 3dfx rendering or multiplayer.
Quitting cancels queued sound before closing `/dev/dsp`, including when the
browser audio clock is suspended.
See the [package guide](../packages/registry/dosbox-pure/README.md) for
commands, device limits and the Node/browser smoke tests.

Native DOSBox recompiler backends generate host CPU instructions, which
cannot execute from Wasm linear memory. The port explicitly disables
them. Generating x86-to-Wasm code is an **optional follow-up**, not a
requirement for this interpreter implementation. It would need a Wasm
code generator, callable-module loading and code-cache invalidation;
no game-speed improvement is promised before measurement.

### Retro emulators

Every shell machine carries three emulators from the `retro-emulators`
package as lazy files, each a libretro core linked with one small frontend
and named for the emulator it is:

| Command | Shorter name | Systems |
|---|---|---|
| `/usr/bin/fceumm` | `retro-nes` | NES |
| `/usr/bin/genesis-plus-gx` | `retro-genesis` | Mega Drive, Master System, Game Gear |
| `/usr/bin/snes9x` | `retro-snes` | SNES |

A 240p test suite ROM for each is under `/usr/share/retro-emulators/roms`.
Nothing is fetched until an emulator runs. Each takes
`ROM [--state FILE | --info | --keys]` and reads the system from the ROM's
extension. The emulator draws on `/dev/fb0`, plays through `/dev/dsp` and
reads the keyboard as a joypad: the arrows, Enter, Right Shift, Z, X, A,
S, Q and W are the D-pad, Start, Select and the face and shoulder buttons.
What each key is on a given system comes from the core itself: every
libretro core names its buttons (`RETRO_ENVIRONMENT_SET_INPUT_DESCRIPTORS`),
so Genesis Plus GX calls Right Shift "Mode" and X "C". The emulator prints
that list when a game starts, before it takes the keyboard, and `--keys`
prints it and exits. F2 saves a state, F4 loads it, and Ctrl+C quits.

Saves are kept per game in the user's data directory,
`$XDG_DATA_HOME/retro-emulators` or `~/.local/share/retro-emulators`, named
after the ROM's file name without its extension, so they last as long as
the computer does (across reboots for a saved computer, until it closes for
a temporary one):

- `saves/GAME.srm` is the cartridge's own save memory, the battery-backed
  RAM a game writes when the player saves inside it. It is loaded when the
  game starts, and written back within a few seconds of the game changing it
  and when the game quits (Ctrl+C, or SIGTERM or SIGHUP, which is how the
  page and the drop handler stop a game). A file of the wrong size is left
  alone and reported.
- `states/GAME.state` is the snapshot F2 saves and F4 loads. It is not
  loaded at start, so a game begins from its title screen or its own save;
  `retro-run ROM --state FILE` starts from a snapshot.

`retro-run ROM` (a lazy file, `/usr/bin/retro-run`) chooses the emulator from
the ROM's own bytes, not its name: the iNES magic, the Mega Drive `SEGA`
header, the Master System and Game Gear `TMR SEGA` header, or a SNES
header checksum. A file that matches none of them is refused with a
message. It passes further options to the emulator. With no argument it
runs the NES test suite. `retro-run --identify FILE` prints the system it
detected (`nes`, `md`, `sms`, `gg` or `sfc`) and exits 0, or exits 1 when
the file is not a ROM. `retro-run --keys [FILE]` prints the key list for
that ROM's emulator.

Dropping a ROM, or a folder holding ROMs, on a machine plays it. ROMs are
recognised by their contents, because collections name them `.rom`, `.bin`
or nothing at all: the image's exchange rule `90-retro-rom.handler` takes
every drop that the game machines' rules do not, and
`/usr/libexec/kandelo/retro-load-rom` asks `retro-run --identify` about
each file whose name could be a ROM (a console extension, `.rom`, `.bin`,
or none). A drop with no ROM in it goes to `exchange-save`, so it is saved
to `~/Downloads` as before. Otherwise the handler copies the drop into
`~/roms` as it arrived (a folder keeps its contents) and runs
`kandelo-page-terminal --display "retro-run ~/roms/NAME"` for the first ROM in
path order (see "Terminal requests" below). The page opens a new terminal
with that command typed at its prompt, stops whatever holds the display,
and shows the display, so the user sees what the drop ran; once the game
exits, Up and Enter in that terminal run it again. The drop's status reads
"opened a terminal: retro-run ~/roms/NAME". Files over 16 MiB are left to
the catch-all.

Where nothing outside the machine opens terminals (the Node host, or no
listener for exchange outputs), `kandelo-page-terminal` fails and the handler
starts the game in the background instead: it stops the emulator if one is
playing, starts `retro-run`, and reports "playing NAME" once the emulator
holds the display, or the emulator's own error. A display already held by
another program is not taken there: the drop fails with a message saying
so.

An emulator started in the background has no terminal (kxchgd starts
handlers with stdin on `/dev/null`), so it reads keys from
`/dev/input/event0`, which the framebuffer canvas feeds while it has focus
(see "Framebuffer (`/dev/fb0`)"). Started from a terminal, including one a
drop opened, the emulator reads the terminal instead. Either way Ctrl+C
quits it. The keyboard is read raw, so no terminal turns Ctrl+C into a
signal; the emulator acts on the chord itself.
Esc alone does nothing, so a stray press does not end a game. The emulator
keeps its boot-lifetime files in the user's runtime directory,
`$XDG_RUNTIME_DIR` or `/run/user/<uid>`: its pid in `retro.pid`. A
background game's output goes to `retro.log` there.

Gated in Node by `host/test/retro-emulators-cli-smoke.test.ts` (each
emulator initialises its core and lists its keys by the core's button
names, including F2 and F4; a European ROM's name sets PAL timing; with no
terminal the emulator reads `/dev/input/event0`, ignores Esc, saves and
loads a state on F2 and F4 and quits on Ctrl+C there; a battery-backed
game's save file is loaded at start)
and in the browser by `apps/browser-demos/test/retro-rom-drop.spec.ts` (a
dropped ROM opens a terminal with its command and plays, takes keys, keeps
running on Esc and quits on Ctrl+C, after which Up and Enter in that
terminal run it again; a SNES ROM named `.rom` still starts Snes9x, a later
drop replaces the game, a ROM with no extension plays, and a file that is
not a ROM is saved to `~/Downloads`). The request format and its routing
are covered by `web-libs/kandelo-session/test/terminal-request.test.ts` and
`exchange-session.test.ts`.

#### Terminal requests

A program in the machine can ask the page for a terminal running a
command: `kandelo-page-terminal [--display[=framebuffer|kms]] [--title
TITLE] COMMAND-LINE` (`/usr/bin/kandelo-page-terminal` in the shell image).
It publishes a Kandelo exchange output of type
`application/x-kandelo-terminal-command`, a small JSON object
`{"version": 1, "command": …, "title": …, "display": "framebuffer" |
"kms"}` (`web-libs/kandelo-session/src/terminal-request.ts`).
`ExchangeSession` hands such outputs to the app's handler instead of the
output tray, and the app opens them as an activity: a new terminal tab
labelled with the title, the command typed at its prompt, and for
`--display` the display owner stopped and the display shown. `--display`
alone means the framebuffer. `--display=kms` is for a program that draws
on the KMS display through the kgpu driver: on a kgpu display machine
the command is written to the terminal's shell through
`kandelo-memgroup`, so it runs in the machine's memory group, as the
driver requires (a framebuffer request stays ordinary there), and a
computer without a KMS display refuses it. The command
runs as that terminal's login user, the same account a guest publisher
already is, so a request grants nothing a program in the machine could not
do itself.

The request is untrusted input. A command must be one line of at most 2,048
characters with no control characters, because it is typed into a shell;
the title is shortened to 80 characters; unknown fields, other versions and
requests over 4 KiB are refused, and a refusal or a failed launch is shown
as a failed entry with its reason. Activities' limits apply (32 per
computer, one starting at a time). A page without a handler keeps the
request as an ordinary output in the tray, and with no output listener at
all the publish fails with `ENXIO`, so `kandelo-page-terminal` exits 1 and its
caller can fall back.

#### Link requests

A program in the machine can ask the page to open a web link in the user's
browser: `kandelo-open URL` (`/usr/bin/kandelo-open` in the shell image).
It is the machine's web browser. The shell image's
`/usr/share/applications/kandelo-open.desktop` registers it as the handler
for `x-scheme-handler/http` and `https`, and `/etc/profile.d/browser.sh`
sets `BROWSER=kandelo-open`, so the xdg-utils package's `xdg-open` reaches
it with a display (through the desktop entry) and without one (through
`BROWSER`), as do programs that read either themselves.

`kandelo-open` publishes a stored Kandelo exchange output of type
`text/uri-list` holding the URL, and exits 2 for anything but one `http`
or `https` URL. The app shows such an output of at most 8 KiB as a link
toast instead of a file to save: it names the machine, shows every URL in
full, and opens nothing until the user clicks Open. A larger
`text/uri-list` output stays an ordinary output.

The list is untrusted input, and the terminal link policy
(`web-libs/kandelo-session/src/terminal-links.ts`) decides where each URL
goes, exactly as for a URL printed in a terminal. A loopback URL names the
machine: it opens through the web bridge when the bridge forwards that
port, and is otherwise shown as unreachable with the reason and never
opened on the user's own computer. Other sites open in a new tab without
this page's URL as the referrer. A URL of any other scheme is shown and
not opened. `apps/browser-demos/test/kandelo-exchange-link.spec.ts` covers
the toast. With no output listener the publish fails with `ENXIO`, so
`kandelo-open` exits 1 and `xdg-open` reports the failure.

### Kandelo session UI

#### Computer library and retention

A computer made from the worktree's partial image keeps its saved
filesystem across reloads but not across rebuilds. The computer records the
build it was copied from (`partialImageSha256`); booting it after
`./run.sh partial` produced a different image discards the saved
filesystem, logs a warning in the boot log, and starts from the new image.
The persistence identity also includes that digest, so saved state can never
be opened against a different build.

The dock's **Web** button opens guest websites; **Graphics** shows graphical
output. **Guide** opens the image-provided instructions and actions.
New visitors default to the **Kandelo Dark** theme, regardless of the system
color scheme. Existing saved theme choices, including Auto, remain in effect.
The early HTML bootstrap and application initialization apply the same theme
policy, including when preference storage is unavailable. Use
**More → Appearance** to choose a palette and Light, Dark or Auto mode.
In full-width mode the bottom tool group is centered on the viewport, not
the space remaining beside the computer label. On narrow screens the label
sits beside the top controls, leaving a full-width, scrollable tool row below.
On phones, the website address gets its own full-width row so the origin and
path remain readable.
The bare shell profile declares no Guide; other profiles keep their useful
image-provided guides. Profiles without a guide omit the dock button.
**More** groups Share setup, Services, Internals, Appearance and Help/About in
a compact popup positioned above its dock button before it becomes visible,
without a sideways entrance. **Share setup…** appears above Services and opens
**Share setup**: its link describes starting inputs, not the live filesystem
or a network invitation.
Activity invitations are captured before managed-computer URL rewriting and
passed through startup in memory. Removing their capability from the address
bar must not discard the selected activity. Failed joins show error feedback,
not green readiness; generic RTC failure reports whether a relay is configured
without claiming to have identified the network failure's cause.
Dismissible panels use an accessible close icon at the top rather than a
duplicate footer button, and clicking outside closes them. Native About and
Open website dialogs also support Escape; clicking their padding or dragging
from inside to outside does not dismiss them. Closing a connection picker
hides it without cancelling its host-owned connection attempt. Boot progress screens retain their existing non-dismissible behavior;
explicit transaction cancellation and session-leaving actions remain separate.
Terminal click-to-focus ignores dialogs, popovers and their dismissal layers,
so interacting with a panel does not queue a competing terminal focus request.

The dock's **Library** opens a gallery of stored computers, with a List view
available. **New computer** lives inside Library. Creation first chooses a
distinct filesystem image (not a separate image card for each boot profile),
then a name, boot profile and Saved/Temporary retention. Shell, Node.js, Doom,
Quake and the other shell-image profiles share one image card. These listings
use tracked image metadata; the actual boot still validates the mounted image's
own declarations.

Temporary is the default for both automatic entry and explicit creation. The
creation form warns about cleanup, and the dock keeps a separate Temporary
badge visible rather than relying on a possibly truncated computer title.
Keeping an existing saved computer does not change its retention on reload.

Every new computer starts with an editable three-word name, such as
`Bouncy Mango Otter`, selected from playful moods, flavors and animals.
The refresh icon button, labelled **Generate another name** for assistive
technology and on hover, replaces the creation form's suggestion without creating
or renaming a computer. Suggestions avoid the current name and names already in
the library; manual editing remains available. Names survive reload
and boot-profile changes; existing computers are not renamed. The underlying
UUID remains the unique storage and URL identity; a friendly name is neither an
access token nor a globally unique identifier.

Computer metadata records `storageFormat: "kandelo-opfs-image-v1"`, displayed
as **Journaled OPFS image** during creation and in Library. It identifies the
computer's OPFS image-and-journal storage layout independently of its source
VFS image, boot profile, Saved/Temporary retention and integrity-check policy.
Future storage implementations must use distinct format identifiers and an
explicitly supported open path; unknown identifiers fail without replacing
the computer's files. There is no format selector or conversion in this PR.
The identifier does not replace the existing binary image, manifest or
journal format/version checks.

Library marks the active entry **Current computer** in either layout, with an
accent border and a disabled **Delete** button. Its hover message asks
the user to open another computer before deleting it. The marker follows the
current computer UUID, not its editable name. Storage leases still enforce
deletion exclusion independently of these presentation controls.
List view surrounds the current row with a full border. Each entry also names
its initial image alongside the storage format, independently of the selected
boot profile. Unrecognized images are labelled VFS image rather than guessed.

**More → Help & About** links to feedback on GitHub, the Kandelo blog and the
repository. **About Kandelo** opens an introduction and technical overview,
with the same links. These links do not trigger an automatic feedback invitation
or add separate community dock buttons.
Activities offer **Network...** for network activities, followed by
**Start** for local launches aligned at the right edge of each row. Connecting
reuses a live network session, or creates one when none exists, and prepares
an invitation link. **Restart network session** is an explicit setup option
and requires confirmation because it disconnects current peers. Activities that require the room's hosting computer never silently
replace a joined session.

The dock's **Temporary** tag offers the same confirmed **Keep this computer**
operation as Library. It changes retention, not filesystem format or directory.
Keeping a computer recommends deleting it individually through Library when
it is no longer needed, rather than clearing the origin's storage. Deleting
a non-current computer always asks for confirmation. Saved computers also
require typing their exact displayed name; temporary computers do not. The
current computer remains protected from deletion. The Temporary badge retains an
accent background in both light and dark themes.
Boot has a dedicated log view independent of the selected Internals tab; the
Internals tab preference remains available after boot.
The Library and creation dialog close when boot begins so that view is visible.

**More → Services** reports current supervisor state separately from next-boot
enablement, and runs the image's delegated service-control command as the
normal guest account. Starting a service may stop its declared conflicts.
**Shortcuts** replaces the Guide dock button. It is hidden when no running
service declares actions, scripts or a companion. Service controls are not
shortcuts, and a selected boot profile is not evidence that a service runs.

Images declare these services in `/etc/kandelo/services.json`: version 1 with
a `services` array. Each entry has an `id` matching its dinit target, `title`,
`port`, and optional `shortcuts` using the existing action/script/companion
schema. IDs must be unique bare service names; catalogs are bounded to 64
entries and 64 KiB. Unsupported versions and fields are refused explicitly.
`kandelo-service inspect` returns the versioned `KANDELO_SERVICES` tab-separated
report from the real supervisor; no UI inference from process names or boot
preferences is used. The UI refreshes after its own controls, on focus and
catalog changes, and every ten seconds while the page is visible. Query
failures remove stale shortcuts and remain visible in Services.
The UI waits for the supervisor's actual control socket before querying it.
Captured service-command output belongs to its command result on both Node
and browser, rather than also being broadcast into the boot log. Ordinary
service startup logs and uncaptured terminal output remain visible.
When the declared local preview service stops or fails, a warning with an
icon appears immediately above the dock while Web is selected. It identifies
the last loaded page without hiding or unmounting the preview, and clears
when a service for that port runs again. Remote previews
are not inferred from this computer's supervisor state. Starting a service
through Services reloads the matching local preview at its root; it does not
redirect a remote preview or another port.

The download/decompression overlay disappears when both operations have
completed, releasing keyboard interaction so boot output is visible. Active
image opening and teardown still block interaction; incomplete
decompression and errors are not hidden by a completed download.
Initial persistent-image writing and readback verification also supply typed
byte progress to the overlay. Syslog keeps one row per phase and boot, with a
bar while it runs. Show raw log lists each phase's start and end; warnings and
failures are not hidden by row coalescing.

#### Arbitrary guest websites

On a running computer, **Web** opens an **Open website** picker when no preview
exists. Once a preview exists, its compact origin button (for example,
`http://localhost:8080`) sits inside the address bar beside the editable path.
Click that origin to change the target; the picker starts with the current
computer, port and path. It shows the guest origin, not the browser's internal
service-worker bridge URL. Connection and validation warnings use a highlighted
warning notice that retains the underlying message and screen-reader alert.
Select the protocol (currently HTTP only), this computer or a
connected computer, its port, and the path. Selectors with no alternative are
disabled; when only this computer is available, initial focus goes to the port.
A disconnected selection can still be changed to this computer.
Connected computers are listed
with their advertised hostname and network address; the session host is
marked. The port need not appear in image metadata. Remote servers must bind
a network-accessible interface rather than only their own loopback address.
The command also accepts `host`, `peer-1` through `peer-254`, or a
`10.89.0.N` address for connected-network services.

The existing kernel TCP and service-worker bridge carry the requests. The
picker validates an HTTP guest destination and probes the server before
replacing the working preview. A refusal or server error leaves that preview
intact. Only one connection attempt is admitted at a time. Closing a connecting
picker hides the form but does not cancel its bounded connection attempt.
External hosts, URL credentials, non-HTTP schemes, invalid ports and invalid
peer addresses are refused. This does not publish a public URL or isolate guest
JavaScript from the app's browser origin.

Newly built shell-family images install `/usr/bin/kandelo-preview`:

```sh
python3 -m http.server 3000 --bind 0.0.0.0 --directory /home/projects &
kandelo-preview http://localhost:3000/
kandelo-preview http://host:3000/
```

The command uses version 1 of the `kandelo-preview` terminal extension on
OSC 777. It needs an attached Kandelo UI terminal and refuses
redirected/piped output. Exit status zero means the request was emitted, not
that the server answered; asynchronous failures appear in the terminal and
an app error notice. Successful requests select Web without restarting the
computer or closing the terminal. Replaying terminal scrollback does not
repeat preview requests. A terminal without this extension, including a
plain Node console, does not open a browser pane. No kernel ABI change or
new host syscall is involved. Existing stored computer images are not silently
modified to add the command; create a computer from the rebuilt image to get it.

#### Structured syslog progress

Image download, decompression and OPFS-open reporting attach scalar progress
metadata to log records: a boot-scoped operation ID, label, completed/total
counters when known, unit and status. The log records an operation when it
starts and when it completes or fails; the byte counts between them go only to
the progress overlay. Syslog shows both records as one row, with an
indeterminate bar while the operation runs; completion or failure retires that
bar. Error diagnostics remain visible,
including when the same operation subsequently reports another update.
**Show raw log** restores every retained record in chronological order within
the existing bounded history. Ordinary kernel messages are not parsed for
percentages or suppressed. Rust-internal checks without structured counters
remain ordinary diagnostics.

New `computer.json` records use metadata schema version 2 and require the
storage-format identifier. Earlier prototype schema-version-1 records identify
only this image-backed layout; reads normalize that known metadata schema
without rewriting disk contents, and the next ordinary metadata update records
version 2 and its explicit identifier. A missing format in version 2, or an
unknown explicit format in either schema, is an error. Future formats must not
use the earlier schema's implicit identification.

**Open** starts a stored computer immediately; the running computer shows
**Restart** instead. **Options** opens the profiles declared by its saved
image. **Save** remembers the selected startup profile without restarting.
**Save and Boot** saves the choice and starts the same computer; **Close**
discards unsaved changes and returns to Library. The original composition profile remains part of disk identity;
the selected startup profile is separate metadata. Original image, terminal
session and service-closure checks still run, and the selected service closure
is read from the mounted filesystem. Missing profile assets are fetched under a
32 MiB aggregate intake limit, verified against declared hashes before writing
through the kernel, and installed before guest launch. Existing files are not
overwritten. Download failures are visible boot failures, not replacement disks.

The dock's **Activities**, immediately after **Terminal**, provides a searchable
launcher for the running computer. No activity reboots the computer or changes
its recorded boot profile. **Apps & Tools**, **Services**, and **Demos**
group the installed activities. Category and search controls stay at the top
while the list scrolls, including on phones. A row combines the image's local
launch and its explicitly linked package sharing recipe, so the same activity
does not appear again in a separate network category. **Start** launches
locally; **Network...** opens the existing Network session dialog
with that activity selected. Connections without a local launch have no Start
action.

Activities stays open behind network setup. Closing or canceling that dialog
returns to the same list; a successful network activity can close the picker.
Starting uses the current room or creates one if none exists. Replacing an
existing session remains an explicit, confirmed action. Image-linked services
prepare the selected website before sharing it; the host does not infer the
selected service from a profile name.

The single visible FFmpeg demo plays a 60-second Big Buck Bunny clip with
H.264 video and AAC stereo audio. Its download is pinned by SHA-256 in the
image's asset declarations and is installed before playback. The clip repeats.
Attribution and the CC BY 3.0 license appear in its description and guide:
© 2008 Blender Foundation / www.bigbuckbunny.org. The original film's
[license information](https://peach.blender.org/about/) and the
[MediaElement sample source](https://github.com/mediaelement/mediaelement-files/tree/4d21a042353022326071acb0251ab75cd6bae114)
identify its origin. The framebuffer and SDL test-pattern boot profiles remain
available to explicit diagnostic tests and are hidden from Activities.

Multiplayer procedures retain their declared player requirements; they are not
rewritten into single-player commands. Switching lists clears the search;
returning from configuration keeps the selected list and search.

Each launched terminal has a bounded owned-job record. Independent activities
coexist; another instance of the same activity, two exclusive graphics
activities, or two managed web servers with the same declared host endpoint
conflict. The launcher stops those conflicts before starting the replacement,
not every previously launched activity. Actual display owners and attached
descendants receive SIGTERM, and failure to exit is shown rather than silently
reported as success. Closing the remaining owned terminal family uses the
worker's existing cancellation and release fences. The launcher displays
available activities without a separate running-activities section. Other
user terminals and booted services are not cancelled. Only image/package-declared endpoints are planned;
undeclared socket conflicts still fail through normal guest bind semantics.
Image-declared game menus dispatch into their graphical activity's owned
terminal and follow that terminal's output, rather than taking over TTY1.

A running web-service profile opens its existing website without replacing
init or restarting its database. Other init-only declarations are explicitly
unavailable as activities until they have runtime service definitions; the
launcher neither invents elevated commands nor falls back to rebooting.
Startup selection remains a separate, explicit Library boot operation.

### Image-family prototype

The Library's New computer screen groups the first-party demos into three
physical image families: **Base Shell**, **Web Stack**, and **WordPress**.
Image titles come from optional `image.title` metadata in the image's
`/etc/kandelo/demo.json`; application and boot identities remain profile-owned.
Specialized image recipes remain build inputs and developer fixtures, not
additional Library templates. Existing saved computers and imported VFS images
are not rewritten into these families, and the persistent storage format is
unchanged.

Web Stack composes the existing static nginx, PHP/Adminer, Python Notes, Ruby
Todo, and Redis voting-board payloads onto the package shell. Each has a
separate nginx configuration or application service and its own data directory.
The five supplied website activities share port 8080, so selecting another stops
only the previous managed website service set. Ordinary terminals and unrelated
programs stay open. Redis in this image enables its append-only persistence;
the original standalone fixture keeps its own configuration.

WordPress has one shared core, plugin and theme tree, one PHP-FPM pool, and
both preinstalled database payloads. New computers have two independent sites:
SQLite and MariaDB keep separate posts, settings, database files and uploads
under `/var/lib/wordpress-sites/{sqlite,mariadb}/wp-content`. MariaDB's database
remains under `/var/lib/mysql`; SQLite's is inside its site's content directory.
Per-service nginx configuration selects the site for each request. Switching
services does not copy WordPress core, migrate a database, or merge the sites.
Plugin and theme software is shared, not independently isolated. Uploads are
served from the selected site's directory without executing uploaded PHP;
database files and the SQLite drop-in are not web-accessible. An older
single-site layout is refused rather than silently converted. Shipping both
database payloads means the initial download is not backend-specific.
The composed request router uses its own regular-file pathname, rather than
reusing the LAMP router's prewarmed opcode-cache identity. The remaining
shared WordPress prewarm cache is retained.

The family manifests include website-sharing invitations and the WordPress
MySQL connection, which opens an interactive MariaDB client on the guest.

Each family profile declares its root init program separately from an optional
`activity.shellCommand`. Optional `activity.category` is `apps`, `services`,
or `demos`; `activity.share` names an installed `package/offer`, and
`activity.visible: false` hides diagnostic profiles from the picker. These
presentation fields do not make init-only profiles launchable. The init
program starts the guest supervisor; the shell command is the image's
explicit live-launch procedure. The browser executes web-service
preparation as the normal maker account through a bounded owned command family,
requires successful exit and observed termination, and only then opens its web
preview. It does not infer root commands from profile names or implement a
second service supervisor in JavaScript.

The guest `kandelo-service` helper delegates only `list`, `start`, `stop`, `status`,
`enable`, and `disable` for the image's declared service targets. Its setuid
entrypoint checks the calling account, root-owned configuration paths and
arguments, clears inherited groups/environment, and takes a POSIX process lock
before entering its fixed guest dispatcher. The dinit control socket lives in
a root-only runtime directory. Guest services and their dependencies are owned
by dinit, not by the short-lived browser command job. The independent `machine`
service keeps the supervisor alive when all website activities stop.

Starting an activity stops all competing website targets, including pending
boot starts, before starting the selected target. A failed dinit start
attempts to restore the targets that the supervisor previously intended to
run. Recovery is best effort: a restore request can also fail while the
old site's dependencies are still stopping, and that failure is reported.
An HTTP readiness failure after the new target starts is reported without
rolling back that transition; service switching is not a transaction. The
`status` and `stop` commands expose and control the actual supervisor state.

`kandelo-service list` lists every declared managed activity with its live dinit
state and a separate **NEXT BOOT** column. `not-loaded` means dinit has not loaded
that activity; it is not a claim that the service failed. Running, starting,
stopping, stopped, failed and skipped states come from one supervisor snapshot,
not the startup preference. Listing does not start or enable services, select a
WordPress backend, or load additional service definitions. Supervisor connection
errors fail the command instead of displaying every activity as stopped.

`start` and `stop` change current runtime state without changing boot preference.
`enable` and `disable` atomically publish a guest-side startup preference without
starting or stopping the current application. A boot profile seeds that
preference initially, and changing the profile explicitly reseeds it; an
ordinary reload retains the guest's saved preference. More → Services exposes
these controls, which also work from an ordinary terminal:

```sh
kandelo-service list
kandelo-service start web-python
kandelo-service stop web-python
kandelo-service enable web-python
kandelo-service disable web-python
```

The startup preference is one exclusive website target or no website. It is
separate from the filesystem's byte capacity, browser quota, memory budget and
cache limits. This prototype does not increase those limits.

`host/test/image-families-live.test.ts` exercises the real guest services and
delegated permissions on Node. The browser image-family tests exercise all
five website activities, verify that a refresh creates a new kernel and a
visible running document, and reopen the same computer to check its startup
preference and saved files. Separate WordPress workload tests publish posts,
upload media, and reopen with the original image unavailable. Refresh recovery
is established by the new worker and rendered document, not only by a browser
navigation event or an HTTP response.

Graphics devices are machine capabilities, not prerequisites selected by an
activity's boot profile. The app attaches one persistent KMS display per
kernel, including for the bare shell, and discovers framebuffer/KMS owners
when ordinary shell-launched programs open those devices. The kgpu GPU worker
presents KMS; it starts at the first kick, so a display nobody draws to costs
no GPU worker. The hidden
surface supplies connector geometry and bounded ownership telemetry before an
application starts. The framebuffer and web preview retain separate panes, so
starting graphics does not replace the running website. The dock's **Web**
button opens the website with its address and reload controls; **Graphics**
opens the most recently selected live framebuffer/KMS display. Each button is
enabled only when its surface is available. Switching between them and Terminal
does not remount the website or graphics surface, reload the page, or restart
any guest service. **Activities** follows **Terminal** in the dock. Keyboard/pointer
capture remains scoped to the corresponding surface. No profile is needed
merely to run an ABI-compatible downloaded or newly compiled graphics program.

Memory/worker budgets, root mounts and kernel ABI remain machine-level choices.
Activities do not enlarge Wasm reservations or replace filesystems to satisfy
per-profile resource requests. Browser permission/gesture requirements also
remain in force. Clipboard-agent setup and conversion of init-only profiles
into dynamically supervised services remain separate integration work.

The activity row's **Network...** action uses the same Network
session form as the dock's network button; Activities has no separate
session-setup button.
A declared image sharing link identifies the exact installed package/offer.
It does not grant additional guest permissions or bypass service admission.
Display activities use the same live launch and conflict handling as local
activities.

New computers are temporary by default and can be kept on this device.
Ordinary filesystem writes
use the existing Rust-owned persistent filesystem and journal; no manual
save or checkpoint action is required. Named filesystem checkpoint/restore
is [future work](future-improvements.md#filesystem-checkpoints-and-restore).
A saved computer URL names a local UUID, not an image template or a
shareable copy of its files. Reload reopens that UUID's recorded image/profile
and journal. Missing or damaged metadata fails explicitly rather than silently
creating a replacement computer. Gallery/share links select a starting image
and omit the current local computer ID; they do not share saved changes.
Opening an image/template URL creates another computer; bookmark the resulting
local computer URL or reopen it from Library. Image-backed files persist;
image-declared scratch/tmpfs mounts still reset on reboot.

Boot resolves the selected image's identity before downloading its contents;
it does not prefetch a separate shell image. New disk-backed computers stream
the selected image into their staging storage. Reopening an initialized
computer reads its existing disk and journal without downloading the source
image again.

OPFS worker messages carry bounded, validated paths relative to the origin's
storage root, not `FileSystemHandle` objects. Each worker reopens the named
file without creating missing paths. This covers source staging, image
composition, live disk reads and low-level image exports, including browsers that
cannot clone filesystem handles. Existing computer and generation leases
still protect these files for the operation's lifetime. These are internal
host storage paths, not guest filesystem paths or an origin-isolation boundary.

Internals → Config reports the successfully mounted filesystem's backend,
storage-format identifier, OPFS directory, base file/generation/size, checking
policy, and journal namespace. Its root mount source names OPFS storage rather
than the original download URL. Retention and eviction protection come from
the computer library; a temporary computer can still be OPFS-backed. The base
file size is not logical disk capacity or total browser storage usage.

The filesystem memory table reads `/proc/kandelo/fs_memory` from Rust. Its
values are **admission credits**, not measured resident RAM or disk bytes.
Use Refresh to take a new snapshot; no background polling is installed.
Unavailable details or unsupported report formats are displayed explicitly,
not replaced with guessed defaults. The kernel reference is labeled
`kandelo.kernel`, not an image hash.

The browser storage layout is:

```text
kandelo/computers/<UUID>/
  computer.json          # versioned name, storage format, descriptor, retention, timestamps, on-demand file addresses
  retained/             # empty retention marker, removed to begin deletion
  provisioning/         # removed before the initialized filesystem runs guests
  filesystem/           # disk, redo journal, control files
  scratch/              # disposable deferred-download spools
```

Managed persistence names and their underlying files use the `computer-<UUID>`
prefix; replacement journals retain that prefix. This prototype starts fresh
in `kandelo/computers/`. Earlier `kandelo/machines/` directories and their
`machine.json` records are not read, migrated, or deleted, including by
temporary-computer cleanup. A computer made before its disk was
[the image itself](persistence-durability.md#a-library-computers-files) also
has an immutable base in `filesystem/`. Open the app root to create a new computer; an old
saved-computer URL does not silently substitute a new computer.

Source staging files stay in the owning computer's filesystem directory.
Replacement journals retain that computer's namespace.
The explicit experimental-name interface continues to use its own existing
directory; those experiments are not imported into Library. Directories provide
organization, not browser-origin security isolation.

`BrowserComputerStore.replaceLocalImage` writes a new local disk image for a
computer that boots one, creates `provisioning/` again, and deletes
`filesystem/`, so the next boot initializes a new filesystem from the new
image and every file of the old one is gone. It refuses while the computer
runs in another tab.

**Temporary** computers are also OPFS-backed: their filesystem capacity need
not fit in memory. They survive reload and become eligible for deletion after
24 hours without opening them. Cleanup runs at startup, during Library refresh,
on window focus, and every 15 minutes while the app is open. An active exclusive
runtime lease prevents deletion, and the computer explicitly being reopened is
not expired before it can boot. Browsers cannot guarantee cleanup immediately
on tab closure or while Kandelo is not running. Temporary means scheduled for
deletion, not never written to disk.

**Keep this computer**, beside the Temporary indicator, asks for confirmation
before changing retention metadata without copying the image,
rebooting, or changing its UUID/preview route. **Delete** is available for
inactive computers; open another computer before deleting the current one.
Deletion first removes the precreated retention marker, without allocating a
new file when quota is exhausted, and is retried after interruption. Interrupted
computer creation has a separate marker. Unreadable existing metadata is shown
in Library and preserved for explicit deletion, never treated as an expired
temporary computer. Library metadata is capped at 128 KiB per computer and the
library at 256 computers.

Saved storage is local to the browser profile, not a backup. Explicit saved
creation and keeping a temporary computer request browser storage protection;
Library reports whether the browser granted it. Clearing site data can still
delete every computer. A pending storage-protection permission request does
not block creating or keeping a computer: local retention and browser eviction
protection are separate decisions. A failed last-opened timestamp update is a
visible boot-log warning, not a reason to refuse a readable saved filesystem.
Boot links carrying inputs/scripts retain their existing
memory-backed boot path: the disk-backed initializer does not yet accept those
inputs. Protected candidate/evidence boots also remain outside Library.

A failed boot reports the error's name, its causes and, where the browser
provides one, its stack in the boot log. Progress and teardown lines keep the
name and causes on one line. Names matter because WebKit reports most OPFS
backend failures as `UnknownError` with a generic "unknown transient reason"
message and an empty stack, while a quota denial is `QuotaExceededError`.
Because that error has no stack, journal initialization and the scratch-spool
create and remove steps also name the storage step a `DOMException`
interrupted.


The Kandelo app at `/pages/kandelo/` keeps the running machine as the primary
browser canvas and exposes related tools through a bottom dock. Dock controls
switch between Demo, Terminal, and Internals views, while dock panes open for
new-machine setup, gallery browsing, system config, and sharing. These controls
consume `KernelHost` state and actions rather than replacing the runtime path.

Opening Internals during boot keeps diagnostics visible while image composition
enriches the boot descriptor and the machine becomes ready. Descriptor updates
preserve the user's open or closed choice; the dock's explicit controls still
close the panel or switch views.

The dock may be collapsed or moved horizontally within the browser viewport;
that placement is UI-only presentation state and does not alter the running
machine, boot descriptor, VFS image, or share/export data.

Theme tokens distinguish decorative fills from readable text. `--k-accent` and
the status colors (`--k-ok`, `--k-warn`, `--k-err`, `--k-info`) supply fills,
borders, and indicators; their `-ink` counterparts supply colored text on app
surfaces. Muted and secondary text also derive from the active palette's text
and surface colors. Solid selected controls pair `--kdock-active-fill` with
`--kdock-active-text`; menus and translucent accent controls use surface text.
This applies to the dock, theme picker, gallery, sharing, and inspector UI in
both light and dark mode. `test/theme-contrast.spec.ts` checks these roles and
shared controls at a minimum text contrast of 4.5:1 across all six palette/mode
combinations, including hover, press, and keyboard focus. It also rejects CSS
that uses decorative hues as text or selected-fill text without its solid fill.
Touch controls and display prompts own opaque backgrounds so guest pixels
cannot wash out their labels. Disabled controls and decorative preset glyphs
are outside that text-contrast check.

Image-declared demo guides from `/etc/kandelo/demo.json` remain part of the
machine presentation owned by the demo image. Guide actions may run terminal or
web actions through `KernelHost`, but they do not replace process supervision,
VFS state, networking, or runtime behavior.

Lazy VFS diagnostics have two intentionally different `KernelHost` views.
`lazyDownloadHistory()` is a 512-event chronological ring for recent transport
detail. `lazyDownloadSummaries()` is the complete attached-kernel-lifecycle
ledger: it retains one latest record per distinct asset, including its
first/start/update times and complete raw-event count. Its size grows with the
number of distinct assets retrieved during that kernel lifecycle; it has no
fixed asset cap. `subscribeLazyDownloadSummaries()` reports both event updates
and lifecycle resets. The Lazy Load inspector and acceptance tests use the
summary ledger, so response chunk volume cannot erase evidence that an earlier
download completed. Both views reset when the kernel is replaced; neither is
persisted as a machine snapshot.

Cross-origin browser fetches are routed through `public/service-worker.js`,
which defaults to `https://wordpress-playground-cors-proxy.net/?`. Only GET
and HEAD requests are wrapped in the proxy: the proxy exists to make
CORS-less read-only resources readable under COEP, and its only POST
authority is the reviewed `git-upload-pack` boundary, which targets the proxy
URL deliberately. Requests with any other method go directly to their target,
including guest HTTP requests issued by controlled kernel workers, so that
server must grant CORS itself. A CORS-less POST fails at the browser's CORS
boundary; the service worker cannot make it readable. Override the proxy with
`VITE_CORS_PROXY_URL` when testing another proxy:

```bash
cd apps/browser-demos
VITE_CORS_PROXY_URL='https://your-proxy.example/?' npm run dev
```

An explicit guest `BrowserKernel({ corsProxy })` configuration already directs
requests to the proxy in `NetworkIO`. Those deliberate requests keep their
existing route and header policy. The GET/HEAD automatic-wrapping boundary
applies to unwrapped page and worker requests, including guest fetches from
an embedder without an explicit backend proxy.

Proxy prefixes ending in a bare `?` receive raw target URLs; `?url=`-style
prefixes receive percent-encoded targets.

`BrowserKernel({ corsProxy })` applies one complete immutable proxy profile to
two independent browser transports: guest HTTP(S) requests and external lazy
VFS files or archives. Same-origin lazy assets still use direct `fetch()`. This distinction
matters in a cross-origin-isolated page: lazy materialization must read the
response bytes, so an external response must grant CORS. A CORP header can
satisfy a COEP embedding check, but it does not make an opaque no-CORS response
body readable to JavaScript. Public release assets do not necessarily grant
CORS even though an ordinary command-line client can read them. An explicit
`closedLazyAssets` set remains exhaustive and takes precedence over the network
proxy. A deployment-configured same-origin proxy uses `credentials: "same-origin"`
to admit requests on authenticated hosting, including private Spacefast Spaces.
VFS metadata chooses the artifact target, never this trusted proxy URL. An
external proxy receives `credentials: "omit"`; proxied requests send only the
application origin as Referer (`strict-origin`) for approved-origin admission. Service-worker reprojection uses the same credential rule for
already-proxied requests and automatic cross-origin GET/HEAD wrapping.
The proxy must strip application cookies before contacting the
artifact destination. Redirects to another origin cannot carry those cookies.
Direct same-origin artifact requests keep their caller's credential policy.
The Node.js host is unaffected and continues to fetch its lazy URLs directly.

The current profile allows `Accept`, `Content-Type`, `git-protocol`,
`Range`, `wp_blog`, and `wp_install`, and copies `Range` into
`X-Cors-Proxy-Range` (see "Byte-range reads through the proxy" below). Every
actual proxy boundary projects by case-insensitive field name only and
preserves browser-representable values and occurrences as far as Fetch
permits. Request fields the browser sets or
forbids on every `fetch()` — the Fetch forbidden request-header names plus
browser-owned identity/client-hint fields such as `content-length`,
`accept-encoding`, `transfer-encoding`, and `user-agent` — are omitted for
**any** method, because a guest value for them can never reach the origin
regardless of the allow-list; their omission is the browser's constraint,
not a proxy-imposed loss. This is what lets a body-bearing smart-HTTP
`git-upload-pack` POST traverse the proxy: a browser `git clone https://…`
succeeds because only the application-owned fields, all of which are
allow-listed (`Accept`, `Content-Type`, `git-protocol`), are forwarded. An
anonymous bodyless GET may additionally omit an
application-owned unsupported field and emits a deduplicated diagnostic.
Credential fields (`Authorization`, `Cookie`, `Cookie2`, `Proxy-Authorization`)
are never silently dropped; a request carrying an unsupported one fails before
dispatch. Any other application-owned unsupported field still fails a
credentialed, body-bearing, or non-GET request before dispatch. Direct Fetch
attempts remain unprojected. The development same-origin relay enforces the same
profile as production.

#### Byte-range reads through the proxy

`Range` is in the profile so that a byte-range read (for example, reading a
ZIP archive's central directory from its last 64 KiB without downloading the
archive) can reach the origin. It is relayed opaquely: no Kandelo proxy
boundary parses range syntax.

**Production (measured 2026-09-28).** The default proxy,
`wordpress-playground-cors-proxy.net`, allows `Range` in its preflight and
exposes `Content-Range`, `Accept-Ranges`, and `ETag`. The proxy is a PHP
script hosted on WP Cloud, and WP Cloud's front-end web servers strip the
`Range` header before the request reaches PHP, so a plain `Range` comes back
as `200` with the whole entity. As a documented workaround, that proxy also
reads the same value from `X-Cors-Proxy-Range` and forwards it upstream as
`Range`. The profile names that field in `rangeRequestHeaderAlias`, and every
proxy dispatch (`BrowserCorsProxy.project()` for guest traffic, and the
service worker for page and worker fetches) copies an outgoing `Range` into
it. Both fields carry the same value, which the proxy documents as safe once
`Range` gets through. The alias workaround can be removed as soon as WP Cloud
relays `Range` headers to PHP. A caller's own `X-Cors-Proxy-Range` is never relayed.

**The HTTP cache must stay out of aliased requests.** The browser's HTTP
cache may rewrite `Range` on the wire to fetch only the bytes it has not
stored, but it cannot know that `X-Cors-Proxy-Range` names the same range.
The proxy then answers the alias's range and the cache splices a body shorter
than its `Content-Range`. Measured on 2026-09-28 in Chromium against a
production-shaped fixture (`Cache-Control: no-cache`, strong `ETag`):
overlapping reads of `bytes=50-149` and `bytes=0-199` came back with 50 and
100 bytes. Every aliased request is therefore sent with the Fetch cache mode
`no-store`. WebKit did not show the rewrite.

**Limitation and technical debt: ranged requests through production pay CORS
preflights.** `X-Cors-Proxy-Range` is not a CORS-safelisted request header,
so the browser must send an `OPTIONS` preflight before a request that carries
it, including simple `bytes=N-M` ranges that would otherwise need none.
Measured on 2026-09-28 with five ranged reads of one proxy URL:

| Engine | Preflights for 5 reads |
|---|---|
| Chromium | 5: a `no-store` request skips Chromium's preflight cache |
| WebKit | 1: the preflight is reused for 5 seconds (the Fetch default when the proxy sends no `Access-Control-Max-Age`) |

In Chromium, then, every ranged read costs one extra round trip to the proxy.
A ZIP index read (a tail read, then possibly a directory read) pays it once or
twice. The time cost was not measured. Both the preflights and the `no-store`
mode exist only because of the alias workaround, and both go away when WP
Cloud relays `Range` headers to PHP and the alias is removed; see
`docs/future-improvements.md`.

**`If-Range` is emulated, not relayed.** The proxy's preflight does not
allow `If-Range`, and `If-Range` is never CORS-safelisted, so it is not in
the profile and is never sent. Dropping it would turn a conditional ranged
request into an unconditional one: after the resource changes, a resuming
client would receive a slice of the new version. Instead, the proxy dispatch
applies RFC 9110 section 13.1.5 to the answer. `BrowserCorsProxy.fetch()`
does this for guest traffic, and the service worker for page and worker
fetches. The range goes out without `If-Range`. If the `206` (or a `416` for
a range the resource no longer covers) carries the matching validator, it
stands. Otherwise the dispatch discards it and fetches the whole
representation, exactly what a server whose `If-Range` condition is false
would have sent, since such a server ignores the range. A validator that cannot be confirmed
counts as a mismatch, so doubt costs one extra full request, never a wrong
slice. An entity-tag `If-Range` is confirmed against the proxy-exposed
`ETag`. A date `If-Range` also needs the response's `Date` header to prove
`Last-Modified` is strong, and the proxy does not expose `Date` to scripts,
so through the browser a date `If-Range` always takes the full-request path.
`If-Range` without `Range` is meaningless and is dropped, as servers must
ignore it. Several `If-Range` fields are joined, as Fetch joins them, and
never match. Kandelo's own multi-read code, which issues no `If-Range`, passes
the ETag it already saw to `fetchByteRange()` as `entityTag` and fails the
read if an answer carries a different one.

**Development (`__kandelo_cors_proxy`).** The Vite relay implements the same
profile. Its server-side Fetch requests explicitly use `same-origin` mode;
the default `Sec-Fetch-Mode: cors` causes GitLab's archive hotlink protection
to reject ordinary guest downloads with HTTP 406. This changes the relay's
request metadata; credentials remain omitted and the forwarded-header
allow-list stays in force. GET/HEAD redirects use a fresh server request for
each hop so downloads can move between origins; POST redirects stay refused.
It forwards `Range`, honors `X-Cors-Proxy-Range` the way the
production proxy does (an empty alias is ignored, the alias is never
forwarded, and an alias that disagrees with `Range` is a `400`), asks upstream
for the identity encoding on ranged requests and `HEAD` so byte offsets and
sizes address the stored bytes, relays the
upstream status verbatim (a `206` stays a `206`), exposes `Content-Range`, and
streams the body. A `206` that upstream compressed anyway is a `502`, because
its `Content-Range` would describe bytes the relay does not send. The 100 MiB
cap bounds the bytes one response actually carries, so a 16-byte slice of a
4 GiB file is relayed, while an undeclared body that outgrows the cap is cut
off mid-transfer. A client disconnect cancels the upstream request, before or
after response headers. When the upstream fetch itself fails, the `502` body
names why (for example `getaddrinfo ENOTFOUND` or `connect ECONNREFUSED`) and
the target's origin, never its path or query, and the dev server logs the same
line, so a guest's failed download says whether a name, a connection or a
timeout failed.

**Cancellation through the service worker.** Aborting a proxied range
read after response bytes arrive closes the upstream transfer in Chromium,
Firefox and WebKit. Firefox needs a worker-owned response stream to
propagate the abort. Cancelling the response reader alone still leaves the
connection open on the tested Firefox path. See the
[Firefox range abort reproduction](../tests/runtime-workarounds/FIREFOX-SERVICE-WORKER-RANGE-ABORT/entry.md).

Before headers, cancellation depends on the browser. The service worker
carries the page request's abort signal into the proxied fetch. In
Playwright Chromium and WebKit on 2026-09-26, an abort before headers left
that signal pending, including in a plain pass-through worker. A direct
abort of a relay request cancels upstream in both engines.

**Reading an answer.** A `200` answer to a ranged request is legal HTTP: any
server or relay may ignore `Range`. Kandelo code that issues a ranged read
must use `fetchByteRange()` from `host/src/networking/byte-range-fetch.ts`.
It returns `partial` only for a `206` whose `Content-Range` answers the range
requested: the exact bounded range (clamped to the entity's end), the final
bytes for a suffix range, or a run starting at the requested position for an
open-ended range. Its `bytes()` rejects a body of the wrong length. A `200`
becomes `whole-entity`, a body that starts at offset 0 and is never the
slice. Any other answer, including a `206` for a different range or with a
different `ETag` than `entityTag`, becomes `failed`.

Guest HTTP(S) requests reach the proxy through the same profile and get the
relayed status unchanged. The Node.js host never projects guest requests; it
fetches them directly with `Range` and `If-Range` intact. A guest `curl -r`
therefore sees the same `206` on both hosts, including behind the production
proxy, and a resume whose `If-Range` no longer matches sees the same `200`
with the whole current file. The browser path may spend an extra request to
get there.

Bridge initialization now rejects typed CacheStorage and transition failures.
A worker disappearance or lost acknowledgement after `postMessage` remains a
known boundary: the worker may already have committed irreversible
CacheStorage authority, so a client-only timeout could reject while leaving a
discarded bridge authoritative. Closing this gap requires a coordinated
transaction, cancellation acknowledgement, and restart reconciliation.

### Multiple machines under one service worker scope

The guest HTTP bridge preserves an exposed request `User-Agent`. If the
browser omits that browser-controlled header from the service worker's
`Request.headers`, it supplies the worker's native `navigator.userAgent`
instead. Firefox omits it from intercepted navigation headers even though
ordinary network requests carry it. Without this projection, guest software
such as WordPress can incorrectly disable its visual editor. This does not
spoof another browser, change guest application settings, or change Node's
ordinary HTTP request path.

A single service-worker scope can host several live Kandelo machines at
once, one per booted browser tab. On `init-bridge` the worker mints a
three-word route name for an unmanaged, memory-only computer
(`adjective-color-noun`, e.g. `brisk-amber-otter`, drawn from three embedded
word lists of 128+ entries each). This route name is separate from the
Library's editable computer title. The worker gives that running machine
its own URL space at
`/<scope>/computer/<name>/`. The worker keeps one in-memory `InstanceRecord` per
name in a registry (name -> record), so two tabs under the same scope route
independently and never clobber each other's bridge, cookies, or lifecycle
state.

Experimental persistent computers instead use `p-<64 lowercase hex digits>`:
native SHA-256 derives the name from a versioned domain, deployment scope,
and persistent computer name. This small identity digest is unrelated to the
filesystem's CRC32C checks. The same saved
computer retains its public URL across ordinary reloads and journal-generation
changes; a different computer or deployment has a different route. The route
does not boot an offline computer, transfer OPFS data, or make the computer
available outside this browser origin/profile. A full kernel boot still
creates a fresh session and empty cookie jar; login continuity is separate.

A persistent route claim requires a challenge over its transferred reply
port and two native Web Locks held by the same Lock Manager client: the
actual computer runtime lease and a nonce proof lease. Their client ids are
compared to each other, not to service-worker client ids, whose representation
differs in Chromium. The caller retains the runtime lease until the proof
lock is released and a per-route lock barrier confirms claim drainage. An
unconfirmed barrier quarantines the computer until reload instead of
releasing its lease. This coordinates cooperating same-origin clients; it
does not isolate malicious scripts sharing the origin.

Claims, cookie writes, restoration and offline deletion serialize through the
per-route native lock. Cached session/revision checks fence obsolete writes
and restores; cleanup deletes only the retired session, never a successor's.
Explicit named-computer URLs are preserved in bodies, JSON, Link headers and
redirects rather than receiving the current computer's prefix. Only unscoped
same-host guest URLs receive it. Prototype content already saved with an old
temporary name is not silently reassigned to another computer.

A request is attributed to a machine one of two ways. A path that already
contains `/computer/<name>/` resolves directly to that machine's record; an
unknown or malformed name never falls back to another machine, it is a real
"not found" (see the 503 page below). A root-relative subresource request
with no name in its path — the common case for a page's own same-origin
asset requests — is attributed by the requesting client's id: the first time
the worker resolves a named request for a given client, it remembers that
client is "viewing" that machine, and later nameless requests from the same
tab or iframe keep routing to it. That same client-id bookkeeping is what
makes cross-tab viewing work: opening a machine's `/<scope>/computer/<name>/` link
in a second tab reaches the same running machine and relays through the
bridge on the tab that owns it, rather than starting a second machine, because
the name in the URL always takes priority over any per-client attribution.

Nameless GET and HEAD requests redirect into the viewing machine's URL
space. Other methods dispatch once through that machine's bridge with the
original unread request body. WebKit loses body bytes when replaying a
synthetic service-worker 307, so body-bearing methods avoid that redirect
on every engine. Their browser response URL remains the original request
URL; the guest receives the canonical app path and forwarded prefix and
URI. Owner reconciliation, bridge restoration, and the machine's cookie
and session checks are the same as for explicitly named requests.

After idle termination or restart, the worker recovers a nameless request's
machine from the requesting window client's actual same-origin app URL.
It waits for the durable registry and uses the ordinary bridge restoration
handshake. Host documents remain outside machine routing even if their
request supplies an app-shaped referrer; unknown machines fail explicitly.
Recovery enumerates controlled window clients and matches the request's
client id. It does not look up worker clients: Firefox can wait for a
loading worker's imports inside that lookup while the imports wait for
the service-worker response. Worker imports retain ordinary network
fetching without acquiring a machine's viewer authority.

Each machine has its own cookie jar, keyed by its SW-minted name, so session
cookies for one machine (WordPress admin cookies, for example) are never
visible to another machine's requests even though both live under the same
scope's origin.

Each machine's bridge authority (session id and cookie jar, not its live
`MessagePort`) is also persisted to Cache Storage under a per-name key as it is
established, independent of the in-memory registry. If the browser
terminates and restarts the service worker while a machine's host tab is
still open, the worker has lost every live `MessagePort` but still has each
machine's durable authority record. On the next request for that machine it
broadcasts `need-bridge` to window clients and accepts only a
`bridge-restored` reply whose name, app prefix, and session id match that
exact record, re-establishing the bridge and replaying the persisted cookie
jar. This restart is transient: while the worker waits for the owning tab to
respond, the machine is "reconnecting", not offline, and it recovers without
losing session state once the tab answers.

A machine goes terminally offline only when its owning tab actually closes
(a `pagehide`-driven `instance-closing` message, or — for a crashed tab that
never sends one — the worker noticing on a later request that the owning
window client is gone). Its HTTP authority and cookie jar are dropped, not
its OPFS filesystem. Starting a memory-only computer again mints a new name.
Both saved and disk-backed temporary Library computers have stable routes.
Reopening a disk-backed computer requires its exclusive runtime lease and
reclaims the same stable route with a fresh boot session.

When a machine goes offline or starts reconnecting, the worker pushes a
`computer-offline` or `computer-reconnecting` message to every tab currently
viewing it (any client whose viewing map points at that machine, not just the
host tab). Demo pages that render a web preview of the machine map that push
to the preview's `offline` or `reconnecting` status via
`webPreviewForMachineChromeMessage()`
(`web-libs/kandelo-session/src/machine-chrome-message.ts`); the pane keeps
its existing label and URL and only its status and message change, so a
viewer sees the same preview pane report itself unavailable or reconnecting
rather than disappearing. A request that reaches the worker for a machine
that is offline, or whose name was never minted, gets one 503 HTML page
naming the machine — 503 rather than 404, because the name is a valid route,
the machine behind it is just not running here. This is the raw-request
fallback for any request that has no demo chrome to render a status in, such
as loading `/<scope>/computer/<name>/` directly with no page-side listener
attached.

### Blob-URL iframes (service-worker boundary)

The service worker can only bridge requests from documents it **controls**. A
`blob:` document is not service-worker-controlled (and has no base URL), so its
subresource requests bypass the bridge and hit the static origin instead of the
in-kernel server. This is a real browser boundary, not a Kandelo bug.

It surfaces in the WordPress block/site editor, whose canvas iframe is mounted
from `URL.createObjectURL(new Blob([html]))`: the canvas's
`load-scripts.php`/`load-styles.php` and block-asset requests would 404 against
the origin even though nginx serves them correctly over the bridge.

`public/blob-iframe-interceptor.js` is a reusable, framework-free DOM patch that
neutralizes this class of issue. It hooks `Blob`/`URL.createObjectURL` and the
`HTMLIFrameElement` `src` setter/`setAttribute` so that any iframe pointed at a
`text/html` blob URL is instead rendered from `srcdoc` (an `about:srcdoc`
document, which the service worker *does* control). It is idempotent and a no-op
unless a text/html blob URL is used as an iframe src. The service worker inlines
it (via the `"__BLOB_IFRAME_INTERCEPTOR__"` build-time placeholder, mirroring
`"__CORS_PROXY_CONFIG__"`) into the `<head>` of bridged HTML documents whose
Content Security Policy, if any, allows it, so it applies to app demos, not
just WordPress.
Documents carrying a
`Content-Security-Policy` response header that governs scripts (a
`script-src-elem`, `script-src` or `default-src` directive) retain their
declared script policy: the bridge does not inject the inline helper or change
that header. A policy that does not govern scripts, such as WordPress admin's
`frame-ancestors 'self'`, still gets the helper. The
blob-iframe adapter is therefore unavailable in those documents; ordinary
HTML, assets, requests and same-origin iframes still use the bridge.

Firefox 155 sends same-origin `fetch()` requests with `keepalive: true` to
its network endpoint even when a service worker controls the page. The
WordPress site editor uses that option to save user preferences. On Firefox,
the bridge helper issues these requests as ordinary fetches when their URLs
address the current computer's app. The request then reaches the guest HTTP
server while the document is alive. See the
[standalone routing check](../tests/runtime-workarounds/FIREFOX-KEEPALIVE-SERVICE-WORKER/entry.md).

## VFS Images

Kandelo-provided images follow the [FHS layout](filesystem-layout.md).
This governs guest command paths, service content and writable state, for
both the browser and Node hosts. The app consumes those paths from image
metadata rather than recreating a second layout after boot.

### Consumer-owned product selection

A worktree's [partial image](package-management.md#partial-images) is not a
product and has no place in these registries. On the dev server only,
`vite/dev-partial-image.ts` lists it as its own gallery machine, first,
titled `Partial <image> + <packages>`, with its listing read from the
image's own `demo.json`. The server uses
`<base>@kandelo-partial/image.kandelo-disk` and accepts the old
`image.vfs.zst` URL as an alias. Both use `Cache-Control: no-store`. The
service worker passes these requests straight to the network. A rebuild
reloads the page so it always describes the image on disk.
A production build never carries it. The canonical shell is
optional on the dev server: when this worktree has not built it, its entry
shows the ordinary not-built state, the page still loads, and activity
invitations that need it as the guests' default computer say so instead of
offering a link. `./run.sh browser --partial` serves what is built without
first running the full local build.

VFS product definitions live under `images/vfs/products/` and describe what
an image is. They do not decide where that image appears.
Pages placement is owned only by the Pages VFS product registry.
The Pages registry is
`apps/browser-demos/pages/kandelo/kernel-host/pages-vfs-products.toml`; test
selection is independently owned by `tests/vfs-products.toml`. Their generated
JSON files are canonical checked projections.

Pages presentation membership is a separate reviewed authority at
`apps/browser-demos/pages/kandelo/kernel-host/pages-vfs-product-gallery.json`.
It maps every selected Pages product to the preset IDs that present that image.
The Pages registry check requires exact product-ID parity, requires every
declared preset to exist in `presets.ts`, and verifies the preset's VFS-image
mapping in `live-setup.ts`.

The product catalog and registries remain local build inputs and validation
authorities. Hosted GitHub Pages publication is disabled; the old producer,
canary and atomic deployment gate are no longer in this checkout. Historical
workflow implementations and their evidence remain in Git history. Restoring
a hosted publisher requires a reviewed implementation and fresh evidence for
its package-backed inputs and deployment behavior.

Selection preserves both lazy boundaries. A consumer may lazily compose a
whole VFS product, and a selected product may in turn retain lazy package
layers. Product-derived package roots are not copied into either consumer
registry. This prevents a product from placing itself on Pages and prevents
Pages or tests from becoming competing software dependency authorities.

Browser demos use pre-built **VFS images** — binary snapshots of a filesystem tree containing all runtime files, directory structure, configs, and symlinks needed by a demo. At runtime the kernel parses the image in place and serves it as `/`, replacing what would otherwise be hundreds or thousands of individual file creation operations. An image is a KIFS v3 volume. Images built before that are a `VFSI` container holding an older KIFS tree and an `SDEF` section describing deferred files. Only Rust reads and writes these formats: the kernel reads both (`crates/runtime-core/src/rootfs.rs`), and `rootfs::export_volume` writes the volume for the image tools and for a running computer.

### How it works

For persistent installs, boot progress keeps the source download byte count
separate from decoded filesystem bytes. Compressed sources show a second
decompression bar beneath the download bar; without a known decoded total,
that bar reports bytes with indeterminate progress until staging completes.

Persistent source staging streams decoded bytes through a disposable OPFS
worker. Rust computes the decoded source SHA-256 using fixed-size scratch;
the worker flushes and closes its handle before returning the source receipt.
The positioned composer verifies the stored source with the same Rust digest
implementation before parsing it. These two installation passes check the
downloaded bytes and their stored representation separately; they are not
part of ordinary reopen. Pinned compressed-source authentication remains a
transport check, independent of the saved filesystem's CRC32C checks.
Transport callbacks receive progress only after the relevant bounded source
window has been copied for authentication and decoding.

If worker or composer shutdown cannot prove source-handle closure, the page
retains that source and its ownership lock, refuses further source staging,
and requires a page reload. Each asynchronous setup boundary rechecks this
quarantine before opening a creating directory or dispatching a writer.
Already-created files whose writer was never dispatched can still be removed;
uncertain writers cannot authorize source deletion.
Abandoned-source cleanup leaves files whose OPFS handles are still open
for a later pass. A failed source deletion retains its ownership lock;
neither case authorizes another boot to remove a busy source file.
Reopening a saved computer reports an OPFS restore rather than a download.

The kernel's workers start loading their code while the image downloads
(`PreparedKernelWorkers`). A new Library computer's staged source then becomes
its disk: the page renames the file, and the kernel checks it, installs it and
mounts it. The page then reads the machine from the mounted disk. It does not
use the composer, and it changes no file of the image.

1. **Build time**: A TypeScript build script creates a `KandeloImageFs`
   (`images/vfs/lib/kandelo-image-fs.ts`), writes files/dirs/symlinks into
   it, and calls `saveImage()` (the `vfs-image-helpers.ts` wrapper) to
   produce a zstd-compressed `.kandelo-disk` file. `KandeloImageFs` is a thin
   wrapper over `crates/kandelo-image-module`, a Wasm module with no imports
   (`local-binaries/kandelo_image_module32.wasm`, built by `./run.sh setup`)
   that runs the same Rust writer the kernel uses for export. The exported
   body is sized to the tree; the growth ceiling the machine may use at
   runtime is recorded as a number (`setImageCapacity`), so capacity never
   ships as download bytes.
2. **Runtime**: The page fetches the `.kandelo-disk` file and passes it to
   `BrowserKernel.boot()` / `initFromImage()` (or the ownership-taking
   `bootFromOwnedImage()` / `initFromOwnedImage()`). The main thread
   zstd-decodes it and transfers the bytes to the kernel worker; the kernel
   loads it with `kernel_rootfs_load_image`, refusing an image whose ABI,
   seals or deferred-file sections it cannot verify. Files the image only
   names (lazy files and lazy archives) are resolved by the host on first
   read (`host_resolve_resource`) and kept and checked by the kernel. The
   image is never rewritten: an
   address in the image-owned grammar (`binaries/programs/...` or
   `kandelo-lazy:programs/...`, each naming its package-mirror path)
   resolves to its package member under `lazyAssetDirectory`, `lazyUrlMap` can still pin an
   individual address, and any other relative address resolves against
   `lazyUrlBase`.

A deployment serves exactly what its images reference, and the browser app
keeps no list of lazy files. Each address an image records names its
package member (`normalizeImageOwnedLazyReference` in
`host/src/vfs/vfs-asset-group-reference.ts`), and the kernel worker
resolves it under the lazy-asset directory the page passes
(`imageOwnedLazyAssetDirectory` in
`apps/browser-demos/lib/init/image-owned-runtime-urls.ts`):

- In a production deployment that directory is the authenticated asset
  group. `scripts/build-local-vfs-asset-group.ts` opens each shipped image,
  lists its lazy entries, and stages exactly those bodies, checked by size
  and SHA-256. The `extraLazyMembers` option of `buildLocalVfsAssetGroup`
  names more paths under the binaries root to stage. A page that composes
  its images in the browser needs it, because no shipped image references
  the lazy bodies of those images.
- On the Vite dev server it is the `@kandelo-lazy/` route
  (`apps/browser-demos/vite/dev-lazy-assets.ts`). The route passes the
  member path to the same binary resolver the Node host uses for lazy
  assets (the pinned SourceOnly store under `./run.sh browser`), and only
  that exact answer is served. Outside SourceOnly, the browser test server resolves the
  projected package members before listening so the first guest download
  can start without waiting for index validation. The route streams the
  resolver's file itself, byte for byte. It does not hand the file to
  Vite's `/@fs/` route, which runs a path with no extension (a shell
  script such as sfwbar's `kandelo-sfwbar`) or a JavaScript or CSS
  extension through Vite's module transform and changes its bytes.
  Every answer on the route is `Cache-Control: no-store`, including the
  pinned store's, which is immutable under the store's own
  content-addressed path: the route's URL names a member, not its bytes,
  and after a rebuild the same URL names new bytes. A cached old body
  would fail the image's size and SHA-256 check as an I/O error.
- An image that is not a product activation, such as a `?vfs=` URL image,
  resolves its lazy bodies under the deployment's own asset group, when
  there is one; the image's digests still decide whether bytes are
  accepted.
- A production build without an asset group has no lazy-asset directory.
  Addresses then resolve against the deployment base as written, so a body
  it does not serve fails as an I/O error on the read that needs it. Use
  `./run.sh build-browser`, which builds the group.
- The Node host resolves lazy assets through the binary resolver, which
  applies the same rule. `NodeKernelHost` also accepts the directory as
  `rootfsLazyAssetDirectory`, the peer of the browser option, for
  transports keyed by URL such as `rootfsLazyAssets`.

The image records each body's size and digest, and the kernel checks them
on fetch, so where the deployment serves a body from is transport, not
trust. Adding a package to an image needs only the image recipe and the
package's entry in the supported set.

The production service worker caches complete native responses under the
deployment's `vfs-groups/` directory for later reuse. If storing a completed
response fails, including CacheStorage quota exhaustion, it logs a warning
and returns the original network response with its Content-Length intact.
Network and body-read failures still reject; failed, truncated and partial
responses do not become cached successes. The kernel still verifies the
image-declared size and digest. A completed download does not promise that
the browser retained a cache entry or that the asset will work offline.

Binaries the browser app imports directly (`@binaries/...`) are the other
consumer. The Node CLI's literal `optionalBinary` built-ins are consumers
too, including each alternative entry point. Each must be an output of a package in
`packages/sets/local-supported.toml`;
`scripts/check-browser-binary-supply.ts` enforces this, and
`tests/package-system/browser-binary-supply.test.ts` runs it in CI. A
default `./run.sh local-build` selects the owners of those host demands beside
the active products. After every supported-tree build the engine also
checks the published projection: each host program demand, the kernel, rootfs
and image-writer artifacts, and every lazy body each product image
references must be present at its declared size, or setup fails naming the
path and its consumer. Optional gallery globs are outside this rule; their
artifacts are optional by design.

Machine-booting Playwright specs treat a missing image the same way.
`gotoMachineOrSkip` fails when the machine's product is one the supported set
declares, and any Vite error overlay fails the spec with its message. Only a
product outside the supported set is skipped as optional content.

Kandelo opens saved OPFS computers in their activated filesystem format.
Internals → Config shows the KIFS version reported by the mounted root.
A new Library computer gets at least 1 GiB of sparse logical space.
Custom volumes retain their declared capacity when an explicit host
upgrade is requested. Subsequent boots inspect the checked-image header and the small
activation records, then open the selected volume directly. Staging requires
origin storage for the live data and metadata while the old generation
is still present. A new Library computer has no older generation. See [saved-computer upgrades](persistence-durability.md#upgrading-a-saved-computer).

The legacy image used to distribute the canonical shell has a 512 MiB filesystem ceiling. Products that
copy that shell and add their own application tree use a separate 768 MiB
profile: the image writer accounts free data bytes and free inodes
separately against the declared ceiling, so merely having free data space
does not guarantee that another file can be created. `cargo xtask vfs-image
build --base <shell> --shell-derived` (`tools/xtask/src/vfs_image_build/derived.rs`)
rejects a product build unless at least 64 MiB of data blocks and 8,192 inode
slots remain after its immutable contents are written. This makes runtime
allocation space a checked artifact contract instead of allowing an image to
build successfully and then fail with `ENOSPC` during normal browser
initialization. The composer also preserves the shell's ABI and exact
package-shell composition while rebinding the exact shell artifact as the
derived product's direct base and replacing its builder id and capacity. It
validates the inherited experimental terminal-session declaration and
requires the serialized artifact's encoded growth ceiling and capacity
metadata to equal the 768 MiB product profile. A future product that
intentionally needs a larger reviewed profile must pass that exact ceiling
explicitly rather than silently drifting from its browser consumer; an
override cannot select a smaller profile. Host-tree copies fail the build on any read or VFS write error.
Intentional omissions are declared through the copy helper's `exclude` option,
and every unexcluded symlink must be preserved explicitly or the build fails.

`saveImage()` also walks every resident Wasm file and rejects stale ABI or
fork-instrumentation state. A package that intentionally disables fork
instrumentation may narrow that check only with an exact canonical VFS path in
`wasmArtifactPolicies`; the builder's declaration must agree with the selected
generated package projection. Missing, deferred, non-Wasm, duplicate, or
noncanonical policy paths fail the build, and all other Wasm paths retain the
normal whole-image validation. `skipWasmArtifactCheck` is not an alternative
for a product-specific executable policy. A direct dependency may authorize
such a policy only from its exact immutable xtask program-cache generation,
including the selected cache key and declared source-artifact path. Generic VFS
artifact lookup continues to support relocated build inputs and local source
overrides, but those paths do not carry enough identity to authorize a Wasm
validation exception without a separate content-bound receipt.

### Selecting a machine: `?vfs=` and `&profile=`

A Kandelo VFS image describes the machine it contains, in a tracked
`/etc/kandelo/demo.json` baked into the image
(`web-libs/kandelo-session/src/demo-config.ts`). The browser app holds no
machine identities: no id list, no per-id switch, no per-id spec table. `?vfs=`
alone is therefore enough to boot a first-party machine or a stranger's image,
and both travel one code path.

**Library → New computer → Import disk image** accepts a local `.kandelo-disk`,
`.vfs`, or `.vfs.zst` file by picker or drag and drop, or an HTTP(S) image URL.
Kandelo keeps local source files in the new computer's browser storage and downloads
URL sources through the same loader as `?vfs=`. Imported computers reopen
through the Library or their `?computer=` URL on the same browser profile.

An image may declare several profiles — the shell image carries `shell`,
`node`, `doom`, `quake`, `freeciv`, `modeset`, `sdl2`, `scummvm`, `love`,
`cage`, `sway`, `sway-sfwbar`, `labwc`, `wayland`, and `omarchy` — so one channel selects one:

1. `&profile=<id>` on the page URL.
2. else the image's own `defaultProfile`.

`&profile=` is the *only* channel a profile id travels on. A fragment on the
`?vfs=` image URL itself (e.g. `?vfs=https://cdn/shell.kandelo-disk%23doom`) is
never read as a profile id, and the app never writes one: `galleryItemUrl`
and every other link the app generates carry `&profile=` alone, with no
fragment appended to the image URL. (URL-identity matching still ignores any
fragment a hand-written `?vfs=` URL happens to carry — a fragment is never
part of a resource's identity — but that is ordinary URL hygiene, not a second
profile channel.)

An id no profile in the image declares is a **loud boot error** naming the
profiles the image does declare — never a silent fall back to its default. An
image with no `/etc/kandelo/demo.json`, or a malformed one, fails the boot
with that reason; nothing synthesizes a fallback machine.

The gallery roster includes the cage kiosk and sway desktop profiles from
the shell image. Their browser tests resolve that image through the current
`?vfs=...&profile=...` launch path and require built products. The repeated
browser-memory sequence includes cage with a live terminal, then switches
away through ordinary machine teardown. The graphics inventory records which
combined-tree integration checks have actually run.

The older `?demo=<id>` parameter is **removed**. It named one of a dozen ids
the app held, which is exactly what image-owned machine definitions delete. It
is ignored rather than rejected, so links in the wild degrade instead of
breaking: `galleryItemUrl` has always written `?vfs=` alongside it, so such a
link still resolves its image and boots that image's declared default profile.

A link shared before the fragment channel was removed may look like
`?demo=doom&vfs=https://cdn/shell.kandelo-disk%23doom`: the now-dead `?demo=` and
the now-ignored image-URL fragment both named `doom`. Opening that link today
still resolves the `?vfs=` image, but — since neither `?demo=` nor the
fragment is read — boots the image's declared `defaultProfile` instead of the
profile either of them named. For the shell image that means such a link now
boots plain `shell`, not `doom`. This is an accepted, deliberate cost of
removing the second channel, not a bug: re-sharing the link with `&profile=`
produces a URL that keeps working.

Each built-in VFS image has one trusted source and resource identity. The
loader verifies that the URL exactly matches the current built-in image before
granting its larger resource limit. A query parameter or URL fragment cannot
give an unrelated image that limit; images consumed by the general live host
use the bounded custom-image profile when they do not match. The specialized
Node host always boots its fixed built-in image rather than consuming a `vfs`
override.

Resource ceilings are host policy, not image authority: `runtime.requests` in
`demo.json` is a REQUEST that `live-setup.ts` clamps (worker count, memory
pages, VFS byte ceiling). Gallery membership is likewise curated, in
`apps/browser-demos/pages/kandelo/gallery-roster.json`; an image cannot claim a
place in the gallery by declaring one. Every displayed byte — title, summary,
accent, glyph — still comes from the named product's own tracked demo config.

```typescript
// Typical demo pattern
const [kernelBuf, vfsImageBuf] = await Promise.all([
  fetch(kernelUrl).then(r => r.arrayBuffer()),
  fetch(vfsImageUrl).then(r => r.arrayBuffer()),
]);

const kernel = new BrowserKernel({ onStdout, onStderr });
// The image is decoded on the main thread and handed to the kernel, which
// owns `/` from here on; the page keeps no filesystem.
const { exit } = await kernel.boot({
  kernelWasm: kernelBuf,
  vfsImage: new Uint8Array(vfsImageBuf),
  argv: ["/bin/sh", "-l"],
});
```

### Script-carrying share links

The Share button in the dock produces links of the form
`…/?vfs=<image>&profile=<id>#k1=<payload>`. The fragment is a versioned,
gzip-compressed
boot descriptor (`web-libs/kandelo-session/src/boot-descriptor.ts`) that may
carry optional `inputs` and `parameters` fields. The payload is validated
with hard caps and loud `BootDescriptorError` failures. A malformed or
oversized fragment rejects the boot with a visible error; it never falls
back to booting as if the fragment were absent.

Boot inputs carry named, sha256-verified files materialized into the kernel
VFS before the initial shell. The library in
`web-libs/kandelo-session/src/boot-inputs.ts` validates every input's
compressed bytes, decompresses (gzip-transported payloads are supported),
and verifies the final sha256+byteLength before writing to the VFS. Inputs
are all-or-nothing: if any input fails verification, no changes occur.
Resolver-kind inputs fail materialization loudly when no resolver is
registered (the production registry is empty; inline sources only today).
The image composer stages the input directories and returns the verified
file bytes separately. After kernel initialization mounts a fresh tmpfs at
`/run`, the boot path writes those files and their manifest into the live
filesystem before launching any guest process. Files placed only in the
root image beneath `/run` would be hidden by that mount.

Opening a script link boots the machine selected by the query parameters
(the fragment cannot select an image the query parameters could not) and
materializes the boot inputs. A script travels as input id `"script"`
→ `/run/kandelo/inputs/script/kandelo-link.sh` (mode 0o755). An input
manifest at `/run/kandelo/boot-input.json` (mode 0o644) records the
materialized result: the manifest's own `version: 1`, the descriptor's
`parameters`, and one entry per successfully materialized input (id,
filename, guest `path`, byteLength, sha256) — not the raw descriptor
`boot.inputs`/`boot.parameters` fields verbatim. When `boot.parameters.runScript`
names the "script" input, Bash runs it before displaying the initial shell's
first prompt, using the interpreter recorded in `runScriptShell` (default
`bash`). After a blank line, `Running script:` introduces the source in the
terminal's existing ANSI bright-blue palette color, which follows theme
changes. A blank line separates the source from its output, which uses normal
terminal colors. The filename and launch commands are not echoed. The execution
command is added to Bash history, so Up Arrow recalls it for editing or
rerunning. The startup hook clears itself before execution and runs only in
the first terminal. The file remains available
for editing after boot. The script takes the image's own `init.shellCommand`'s
place in the launch sequence. Navigating to a different machine from the
gallery drops the fragment.

Links built before boot inputs were folded in could carry a top-level
`script: { text }` field on the descriptor (superseded by `boot.inputs` +
`boot.parameters.runScript`). The decoder tolerates that unknown field
rather than rejecting the link, so such a link still boots — but the script
field is ignored: no script is materialized or run. The machine log carries
a visible warning so this isn't silent: a warn-level dmesg line at the start
of boot, from `apps/browser-demos/pages/kandelo/kernel-host/live-setup.ts`,
names the ignored field.

Caps enforce untrusted-input boundaries: maxBootInputs, 32 KiB carried per
inline input, 2 MiB inflated per input, aggregate input size, 32 KiB
parameters JSON. Zero-byte inputs are accepted; the dialog simply skips
empty scripts during authoring.

Scripts currently run without a confirmation step. A setup link describes
starting inputs, not a saved computer's live filesystem. The earlier
ephemeral-only rationale no longer describes the browser's disk-backed
computers; it must not be used as a persistence or isolation guarantee.

### Kandelo demo metadata

VFS images can also carry UI presentation metadata at `/etc/kandelo/demo.json`.
The Kandelo live loader reads this file immediately after restoring the image,
before kernel instantiation, and uses it to decide which surface should be
primary during boot and after the demo is ready. This keeps demo-specific UI
preferences with the image instead of hardcoding them in the page loader.

```json
{
  "version": 1,
  "profiles": {
    "wordpress-sqlite": {
      "presentation": {
        "bootPrimary": "syslog",
        "runningPrimary": ["web", "terminal", "syslog"],
        "terminalAccess": "drawer",
        "internalsAccess": "drawer"
      }
    }
  }
}
```

The tracked JSON file **is** the artifact. No build step constructs this
object: the image's manifest installs it with
`/etc/kandelo/demo.json f 0644 src=packages/registry/<image>/<name>-demo.json`,
and the image builder copies the reviewed file byte-for-byte. Every tracked
source is listed in `TRACKED_DEMO_CONFIG_SOURCES` in
`images/vfs/scripts/tracked-demo-config.ts`, and
`scripts/check-image-demo-config.ts` validates all of them and
byte-compares each single-source image's baked copy against its tracked
source. Images without
this file still boot with Kandelo's generic presentation defaults, but the
Kandelo app does not carry demo-specific presentation fallbacks.
A profile that needs a large file from the web should declare it in the image as
a [deferred file](#deferred-files-from-the-web). A profile can also list files
in `assets`, for an image that was built without them. The page installs those
on the running computer's disk before init at each boot, checks them when
`sha256` is provided, and keeps a file that is already there.

The schema is PROFILE-ONLY. `version`, `defaultProfile`, and `profiles` are
the only top-level keys; every machine block below belongs to a
`profiles.<id>` entry, and declaring one at the top level is a validation
error naming it. There is no top-level fallback for a profile that omits a
block — a machine field is read from the selected profile or from nowhere.

Alongside `presentation`, `assets`, `guide`, and `exchange`, a profile may
declare these blocks.

- `identity` — what a listing shows for this profile: `title`, `summary`,
  `accent` (`#rrggbb`), `glyph` (1–4 characters), and optionally `packages`
  (a list of package specs, at most 64). There is no `base` field: the app
  computes `kandelo:shell@abi<N>` from the ABI it was built with, and real
  ABI compatibility is enforced by the `__abi_version` check on binaries.
- `runtime` — what the machine needs: `features` (any of `framebuffer`,
  `kms`, `evdev-input`, `clipboard`) and
  `requests` (`memoryPages`, `maxWorkers`) which the host clamps to its own
  policy.
  `clipboard` says the image runs an agent on `/dev/kandelo/clipboard`
  (kclipd), so the host turns a browser paste over the machine into an
  offer on it, and a copy chord over the machine into a copy-out from it;
  it rides on the DOM input source, so the parser rejects it
  without `evdev-input`. `kms` asks for the KMS display, which every
  machine's GPU worker draws; its programs link the kgpu driver, which
  serves only programs in the memory group that has the GPU, so `kms`
  requires a `runtime.memoryGroup` with `gpu: true`, and the app boots it
  only when the deployment serves the GPU executor
  (docs/architecture.md, "The presenter and the display sink"). The two
  display features the Rust GPU switch retired (`kgpu-display` and the
  earlier GL scanout feature) are refused by name: the error says the
  feature was retired and that KMS displays always present through kgpu.
  There is
  no `network` flag: it gated no socket syscall, and a field that reads
  like a sandbox control without being one is a trap for third-party
  images.
- `init` — what this machine runs. Exactly one of three mutually exclusive
  shapes, so the exclusivity is structural rather than a cross-block rule:
  - `{ "target": "<name>" }` — a bare dinit service name matching
    `/etc/dinit.d/<name>`. It selects among init configurations the image
    already carries; it is not a command vector.
  - `{ "program", "args", "cwd"?, "uid", "gid" }` — exec a program from the
    image directly as pid 1, for an image that ships no service manager.
    `program` must be an absolute normalized path inside the image. `uid`
    and `gid` are REQUIRED non-negative integers: defaulting to 0 would hand
    root to any image that omitted them, and defaulting to 1000 would invent
    an account convention an image may not share.
  - `{ "shellCommand": "..." }` — a command line (at most 4096 characters)
    run in the machine's login shell after boot. This is the shape for a
    machine that is one program over an ordinary shell, such as fbDOOM or
    the KMS fluid sim; exiting the program returns to that shell.
- `web` — readiness signalling for the web pane: `requiredPorts` (non-empty,
  at most 64), `probeHttp` (defaults to true), and an optional `probePath`
  that must be a plain absolute path.
- `display` — `minWidth`/`minHeight`, the smallest surface the machine
  expects to be usable at. A floor the machine states, not a size it imposes.
- `defaultProfile` (top level) — which profile a bare `?vfs=` URL boots.
  An image with exactly one profile needs no declaration; an image with
  several must name one.

A profile's `exchange` block holds the file picker's `label` and
`accept` hints, which shape only the page. A guest program can read its
own profile's metadata from `/etc/kandelo/demo.json` for the profile the
session records in `/run/kandelo/profile` (the profile id and a newline,
written into the fresh `/run` at each boot, like the boot inputs; absent
on the Node host); the game importer reads the profile's runtime features
there.

Files reach a machine through Kandelo exchange (`docs/architecture.md`,
"Kandelo exchange"), not through the profile. Dropping files or folders on
the terminal, framebuffer, or display surface, or choosing them with the
dock's "Send files" button, offers them to the machine as one batch. The
machine's agent and its handler rules decide what happens: the game
machines' rules load a WAD, a pak or zipped game data; on every shell
machine a NES, SNES, Mega Drive, Master System or Game Gear ROM is kept in
`~/roms` and played (see "Retro emulators" below); and the catch-all saves
anything else to `~/Downloads`. Each batch gets a toast with its
status and outcome; outputs the machine publishes appear in a tray with
Save and Dismiss. Run `kandelo-publish FILE` inside the guest to offer a file
for saving; see the [file-transfer guide](../docs-site/guide/moving-files.md)
for user and agent examples, directories, streams, and command options.
Save streams through `showSaveFilePicker` where the
browser has it, and otherwise buffers the output and downloads it. A
machine with no agent shows "This machine doesn't accept files" and refuses
the drop. A profile may add presentation hints:

```json
{
  "exchange": { "label": "Load WAD", "accept": [".wad"] }
}
```

`label` adds a labelled button for the picker on the display surface's
dock, and `accept` filters that picker. They are hints only; the guest's
rules stay the authority. The retired `ingest` block is refused with a
message pointing here, never silently ignored.

A profile may also declare up to four dock buttons that replace the machine's
foreground program. The browser UI shows them on the display surface's dock,
before the exchange button:

```json
{
  "dockActions": [
    {
      "id": "demo",
      "label": "Run the demo",
      "description": "Shown as the button's tooltip",
      "restart": "/usr/bin/run-demo"
    },
    {
      "id": "freeware",
      "label": "Play a freeware game",
      "menu": [
        {
          "id": "lure",
          "label": "Lure of the Temptress",
          "detail": "6 MB",
          "restart": "/usr/bin/scummvm-play lure"
        },
        {
          "id": "helga-deep-in-trouble",
          "label": "Helga Deep in Trouble",
          "unavailable": "needs the Wintermute engine's JPEG support"
        }
      ]
    }
  ]
}
```

An action declares exactly one of `restart` (the button runs it) or `menu`
(the button opens a list of up to 40 entries, and the chosen entry's
`restart` runs the same way). An entry's optional `detail` is shown beside
its label and `group` collects entries under a heading. An entry the image
knows about but cannot run declares `unavailable`, the reason, instead of
`restart`; the menu shows it disabled with that reason, so the gap stays
visible rather than silently missing.

A display machine's command (its `init.shellCommand`) is a long-lived
program that owns the machine's terminal and a single-owner display device,
so running something else means ending that program first. A click does what
a person at the terminal would: the host types the interrupt character
(Ctrl+C) into the machine's shell PTY, which the kernel's line discipline
delivers as `SIGINT` to the foreground process group, and waits for the
shell's prompt to come back (`KernelHost.interruptShellForeground`). The
prompt is the evidence the program exited and released its devices; if it
does not appear within ten seconds the action fails visibly and the command
is not sent. A program that reads its keyboard from a raw-mode terminal, as
fbDOOM does, has turned the line discipline's signal keys off, so Ctrl+C
reaches it as an ordinary keypress and it keeps running, exactly as it would
on any Unix terminal. The framebuffer pane therefore ends its display
program the way the display panes always have: it sends `SIGTERM` to the process
bound to `/dev/fb0` and waits, for at most ten seconds, until that process
has exited and the kernel has released the device; when nothing owns the
device it falls back to Ctrl+C. Only then is `restart` written to the shell,
exactly as if typed. Like `init.shellCommand`, `restart` is the image author's
command, never user input. `id`s must be unique within the profile, and
entry `id`s within their menu.

The runtime treats this file as untrusted image input. It must be a regular
file no larger than 256 KiB, contain valid UTF-8 and JSON, and use a supported
version. The loader validates every profile before using any of them, so a
malformed unselected profile cannot hide behind the current URL. Every
first-party image bakes a reviewed tracked file verbatim, so the baked bytes
and the tracked bytes are identical.

The source-rootfs shell image is the one documented exception. Its
`/etc/kandelo/demo.json` is a deterministic merge of two tracked files —
`packages/registry/shell/source-rootfs-shell-demo.json` (the package-owned
base) and `packages/registry/shell/source-rootfs-shell-demo-profiles.json`
(the image-owned profile overlay) — so the baked bytes are a superset of
either one. The overlay may declare only `version` and `profiles`; the
builder rejects any other top-level key, because composition takes every
other field from the base and would otherwise discard it silently.

VFS images do not need to serialize placeholder device nodes. Both Node and
browser boot replace `/dev` with the authoritative `DeviceFileSystem` and mount
shared memory at `/dev/shm`; image acceptance should exercise devices such as
`/dev/null` only after those runtime mounts exist.

KMS demos use the same metadata path. A profile can set
`runningPrimary` to include `"kms"` and declare an `init.shellCommand` such
as `/usr/bin/modeset`; the VFS image must contain that executable. The
Kandelo app attaches the KMS canvas through the generic KMS surface plumbing,
then runs the image-declared command. Do not add browser-loader branches that
import or spawn a specific `modeset.wasm` file.

Display capability and active display ownership are separate. The KMS
surface stays mounted and measurable while the terminal is selected, so
the next graphical application can discover its display size. The UI
offers the live graphics surface while a process holds DRM master. When
that ownership ends, the selected graphics pane returns to the terminal
and releases pointer capture and held buttons. A later graphical owner
reopens the surface automatically while the view follows the demo. Choosing
Terminal in a graphics-first profile keeps it open across display handoffs.
Dock replacements stop the actual display owner, even
when it was launched from a second terminal. Exiting an unrelated process
leaves it unchanged; a Wayland client exiting does not close its compositor's display.

A dock replacement is a real quit followed by a new start. When the old
owner exits, the terminal becomes selected and Demo is unavailable. The
terminal shows the replacement script's progress and any errors. Demo and
its dock controls return when a new process takes display ownership; a
failed command leaves the terminal visible without a display owner.
Progress subscribes through `dispatchShellCommand`'s awaited `beforeWrite`
hook, after the previous command's queue and prompt readiness. The old
program's returning prompt must not be treated as the replacement exiting.
Prompt readiness checks the end of the complete terminal history, so an
earlier prompt cannot make a currently busy terminal appear ready.

A bitmap interface can declare `presentation.displayScale` (0.5–4 CSS
pixels per guest pixel). The browser advertises a virtual display sized
from the CSS content box divided by that scale, at 96 reference DPI.
For example, a 1440×810 CSS pane at scale 1.5 advertises 960×540 at both
1× and 2× browser density. Fonts, artwork, hit targets, cursor hotspots,
and absolute input all use that one guest grid. The whole bitmap is
scaled for presentation; this does not give raster fonts native-density
outlines. The normal connector bounds, 640×480 through 3840×2160, still
apply. Small panes can therefore fit the minimum mode rather than
maintaining the requested scale. Set this before launching a graphical
client; there is no KMS hotplug or automatic client mode switch. The
virtual connector also lists 17 standard resolutions from 640×480 through
3840×2160, deduplicating its preferred mode. Applications can select those
modes through ordinary SDL/libdrm APIs; the browser fits the chosen scanout
and aspect ratio.

Presentation fits the complete selected scanout and cursor inside the
viewport, scaling up or down while preserving aspect ratio. Only the
rendering canvas captures guest keys, leaving host controls usable.
There is no host-side scaling control: changing the preferred mode does
not resize an existing KMS client, and a saved application resolution can
override the preference on relaunch. Applications with display options
can change their selected resolution through those options. A live UI
scaling control needs application-supported relayout or a working display
resize notification path before it can offer a reliable size change.

An image can declare `presentation.displayMaxSize`, for example
`{ "width": 1280, "height": 720 }`, to prefer a modest virtual monitor.
This uses the CSS-reference grid without HiDPI supersampling. Width must
be a whole number from 640 through 3840 and height from 480 through 2160.
If `displayScale` is also declared, that scale is applied to the grid
first. The page reports the grid and the maximum to the kernel, which
derives the preferred mode (`preferred_mode_size` in
`crates/runtime-core/src/dri/modes.rs`):

1. A grid under the 640×480 connector minimum is scaled up as a whole
   until both axes meet it, so the mode keeps the pane's aspect and fills
   the pane.
2. A grid over the maximum (the declared one, else 3840×2160) is scaled
   down as a whole until it fits, keeping its aspect. Otherwise the grid
   is the mode.
3. A pane whose aspect the range cannot hold at any scale (400×1000
   under a 1280×720 maximum, or a 20×600 strip) is never scaled up. If an
   axis is over its maximum it is first fitted down as in step 2; then
   each axis is clamped into the range: 640×720, 640×600, and 640×720
   for 1000×1500 under 1280×720 (fitted to 480×720 first). The maximum
   always wins, and no axis grows beyond the larger of its own size and
   the minimum, so a transient narrow pane cannot become a near-maximal
   mode that clients keep from startup.

The page reports a pane size once it has settled. While a CSS transition
of a property that moves or sizes boxes runs in the page (the dock's width
follows a viewport change over 0.16-0.2 s, re-sizing the pane about six
times), each new size replaces the held one, and only the last is reported,
about one frame after the transitions end. A compositor that follows the
connector's mode, such as Sway, therefore sees one mode per resize rather
than one per animation step. With no such transition running, a report
goes out at once; a held report waits at most 1 s, even while transitions
keep restarting (`reportKmsDisplayWhenLaidOut` in
`web-libs/kandelo-session/src/kernel-host.ts`).

The bounded monitor reports 96 reference DPI, and the chosen scanout,
cursor and input coordinates all use the actual guest grid.

The maximum constrains the preferred monitor size, rather than removing
higher standard modes from the virtual connector. A guest can explicitly
choose another supported mode. The browser fits that actual scanout; this
setting does not force a live compositor to switch modes after a resize.
Apply it before launching the graphical client.

Cage's normal shell profile instead declares `displayScale: 1`: one guest
pixel per CSS pixel, with no fixed 1280×720 cap and no HiDPI supersampling.
This avoids allocating a Retina-sized monitor, but on a HiDPI screen the
browser enlarges the guest pixels, so text can look softer than Sway's
native device-pixel output. The connector still enforces its 640×480 through
3840×2160 bounds.
An application can choose a higher supported mode explicitly; the profile
does not expose a live density control.

Omitting both `displayScale` and `displayMaxSize` preserves native
device-pixel output and CSS-derived physical size, so compositors and
DPI-aware applications can retain ownership of their scaling. These
settings belong to image presentation metadata, not application font,
theme, or coordinate patches.

Pointer input waits for the first published scanout size; the canvas's
initial allocation is not an input coordinate space. Absolute positions
are confined to valid pixel indices, including captured drags outside
the pane and subpixel rounding at its edges, then encoded in the fixed
0–65535 absolute-device range. SDL and libinput can keep their cached
axis bounds across display mode changes. Sending an out-of-window
position to SDL's direct-display backend can clear mouse focus, hiding
its cursor and dropping window focus for subsequent input.
SDL's evdev adapter also maps inclusive device bounds to inclusive
display pixels, for both ordinary input and overflow recovery. LÖVE uses
SDL2's KMSDRM window/input backend and its upstream SDL mouse module; it does
not interpret device units as pixels or add a separate coordinate transform. The
maximum axis sample reaches the last pixel rather than `width` or
`height`; out-of-range device samples are confined to the same bounds.

Clicking a KMS surface with a guest-rendered cursor captures the pointer
when the browser supports it. A brief **Press Esc to release** hint appears;
there are no pointer-capture dock controls or image-specific settings. Capture
starts after the click's down/up reach the guest, preserving that first click.
Touch taps never request capture.

Locked relative mouse motion accumulates in the same fitted scanout grid as
ordinary absolute input, retaining fractional motion and clamping at the
edges without hidden overshoot. Both evdev and PS/2 consumers receive that
position and button state; clicks use the integrated position rather than
frozen browser client coordinates. Escape, window blur, a hidden document,
pane changes, and teardown release capture and held buttons. Rejected
requests surface an error. Surfaces declaring `hostPointer` keep ordinary
browser pointer handling, since locking would hide their only cursor.
Node input devices are unchanged: pointer lock is a browser presentation
facility, with no guest package or device-mode change.

The display also mounts a transparent cursor plane over the scanout.
Linux `MODE_CURSOR` / `MODE_CURSOR2` requests update its shape, hotspot,
and position independently of application frames, through SDL or libdrm.
The worker snapshots cursor pixels and presents changed state at vblank;
it never paints a cursor into a guest's saved scene or uploads the scene
on cursor motion. The overlay uses the scanout's fitted coordinate space
and cannot intercept input. Both Node and browser retain the same cursor
device state; Node has no visual surface unless the embedder attaches one.

DRI pixel backing belongs to kernel buffer references, including unmapped
PRIME imports, framebuffers, and cursor selections. Retiring a process's
host mappings cannot destroy it. Normal close, forced removal, and failed
spawn cleanup release the same kernel references; only the final-reference
notification destroys host storage and derived GPU textures. Spawn also
retains inherited cursor references, balancing its later close/exec path.

CPU-backed mappings publish only bytes changed since each mapping's last
snapshot. Map/unmap, cursor and scanout presentation, foreign-texture
submission, and imported-buffer readiness synchronize through the same
canonical backing. Importers may write; unchanged readers cannot erase
newer pixels. This is boundary synchronization, not live memory aliasing;
applications must synchronize overlapping writers. Each live mapping uses
at most one BO-sized private snapshot inside the disposable kernel worker,
released on unmap, exec, or exit. Neither snapshots nor guest memory views
are sent to persistent browser realms.


Images can also declare an optional `guide`. When `guide` is absent, Kandelo
does not render a demo panel; this is the intended shape for demos where the
primary surface is enough, such as WordPress and Doom. A guide can contain
button groups, an editable shell script, and optional companion HTML:

```json
{
  "version": 1,
  "profiles": {
    "node": {
      "guide": {
        "title": "Node.js demo",
        "groups": [{
          "title": "REPL",
          "actions": [
            {
              "id": "enter-repl",
              "label": "Open REPL",
              "kind": "terminal.run",
              "payload": "node"
            },
            {
              "id": "send-expression",
              "label": "Send expr",
              "kind": "terminal.write",
              "payload": "process.version\n"
            }
          ]
        }]
      }
    }
  }
}
```

#### Deferred files from the web

An image can hold a file's name, size and SHA-256 without its bytes. The kernel
fetches the bytes when a program first opens the file and checks both values.
Reading does not copy the bytes to the computer's disk: after the computer
starts again, the next open asks for them again, and the browser's HTTP cache
may answer. First-party shells use this for Doom's
`doom1.wad`, Quake's `quake106.zip` and the FFmpeg sample video
(`images/vfs/manifests/shell/shell.kandelo-manifest`), with the address of the
publisher. An `https://` address is an external one: it is not part of the
image's group of files to deploy, and the browser fetches it through the CORS
proxy. `test -f` is therefore true before the download, and opening the file
without a network fails with `EIO`. Keeping the bytes across restarts is
[future work](future-improvements.md#keep-downloaded-deferred-files-across-restarts).

#### Values that the host passes at each boot

An image is the same on every device. What depends on the device goes into
init's environment at each boot and is not stored on the disk, so each boot can
have another value. The page passes one:

| Variable | Meaning | Image default |
|---|---|---|
| `KANDELO_PREFORK_WORKERS` | How many processes a service that starts them all at once may start: 6, or 4 on a phone or tablet | 6 |

The images' `/etc/php-fpm.conf` reads it as
`pm.max_children = ${KANDELO_PREFORK_WORKERS:-6}`. PHP-FPM started by hand from
a shell gets the default.

The public address of a WordPress site needs no such value. The images'
`wp-config.php` and `kandelo-url.php` plugin take it from each request's
`X-Forwarded-Host`, `X-Forwarded-Prefix` and `X-Forwarded-Proto`, which the
service worker sets. A client that connects directly sends none of them, and
gets the site at the root of the address that it asked for.

### Experimental image-owned terminal sessions

An image selects its terminal program with the strict experimental file
`/etc/kandelo/experimental-terminal-session.json`:

```json
{
  "kind": "kandelo-experimental-terminal-session",
  "version": 1,
  "initial": {
    "path": "/bin/login",
    "argv": ["login", "-p", "-f", "maker"],
    "uid": 0,
    "gid": 0
  },
  "afterExit": {
    "path": "/bin/login",
    "argv": ["login", "-p"],
    "uid": 0,
    "gid": 0
  }
}
```

This file completely replaces `/etc/kandelo/shell.json`; the browser neither
reads the old path nor supplies a fallback shell. The experimental name is an
intentional warning that this image-facing session-supervision contract is not
stable. A malformed, oversized, or unsupported declaration fails loudly. An
image without the file has no terminal: the machine boots, the terminal
surface stays unavailable, and no program starts on a terminal.

The loader parses the declaration from the fully staged VFS image, rejects
unknown fields, bounds the document, paths, arguments, and guest IDs, requires
normalized absolute executable paths, and verifies each configured program is
an executable regular file. It then launches the program through the kernel's
normal VFS `exec` path. First-party and custom images use exactly the same
parser and supervisor; image origin does not select terminal behavior.

Each newly allocated logical terminal starts `initial` once. When that process
exits, the same terminal starts `afterExit`, when present, with bounded restart
backoff. Closing and reopening the terminal UI only detaches and reattaches its
renderer; it neither repeats the initial program nor replaces the guest
process. Removing the logical terminal, detaching the kernel, rebooting, or
destroying the host stops its active process and cancels pending restarts.

The canonical rootfs uses root-started `login -p -f maker` as `initial`, then
ordinary `login -p` after logout. Authentication and preauthentication remain
inside the guest `login` program and ordinary VFS account files, not React.
`login` is an eager root-owned `04755` package output; `sudo-lite` and `sudo`
are root-owned `04755` lazy outputs. The writable root image honors those
set-ID modes unless its mount explicitly requests `nosuid`.

`terminal.run` sends a command through the persistent PTY-backed shell.
`terminal.write` sends raw text to that PTY, which is useful for entering input
into an already-running REPL. `guide.companion.srcDoc` runs in a sandboxed
iframe and has no direct kernel access; it can only request parent-approved
actions by posting `{ type: "kandelo.demoAction", actionId }`.

When changing metadata for an existing package-backed image, bump that
package's `build.toml` `revision` so published/fetched binaries are rebuilt.
For local browser artifacts, force a rebuild with `./run.sh rebuild <target>`.

### VFS images per demo

| Demo | Image | Build command | What's inside |
|------|-------|--------------|---------------|
| Shell | `shell.kandelo-disk` | `./run.sh build shell-vfs` | package-built platform rootfs plus shell demo assets; Bash and login are embedded; every other program — sudo, the ordinary command set, and the demo machines' programs — is a first-use package output, and the composer rejects any other program it would embed |
| WordPress | `wordpress.kandelo-disk` | `bash images/vfs/scripts/build-wp-vfs-image.sh` | WP files, nginx/PHP configs |
| LAMP | `lamp.kandelo-disk` | `bash images/vfs/scripts/build-lamp-vfs-image.sh` | MariaDB + WP + configs |
| MariaDB test | `mariadb-test.kandelo-disk` | `bash images/vfs/scripts/build-mariadb-test-vfs-image.sh` | MariaDB + test suite |

The shell recipe registers Harper 3.0.0 as two lazy archive members:
`/usr/bin/harper-cli` and `/usr/bin/harper-ls`. For example, use
`harper-cli lint --format json file.md` for batch checking, or let an LSP
client launch `harper-ls --stdio`. First use of either command downloads the
shared `harper-browser-bundle` ZIP (about 23 MiB for the current build);
launching the other command reuses that archive in the same running machine.
The ZIP compresses both complete executables; it does not deduplicate their
uncompressed code or data. Building `harper` prepares the binaries, and
`harper-browser-bundle` packages them without recompiling. An existing shell
image gains these references when the shell image is next rebuilt.

Node, WordPress, and LAMP are optional demo profiles. Their VFS asset imports
are resolved only after that profile is requested; loading the main shell does
not require or fetch those image bytes. If the selected profile's local or
resolver-managed artifact is absent, the browser reports that exact missing
image and asks the user to run `./run.sh local-build`.

Normal Vite development resolves exact optional binary URL globs through
the verified binary resolver, including the implicit SourceOnly tree.
The authored legacy mirror need not exist for a built image to be found.
Absent assets remain unavailable; provenance failures propagate instead
of being treated as missing files. Lazy globs admit an asset only when its
loader is called. Each admission checks it together with required and already
admitted assets in one provenance tier; an unused optional image cannot block
an unrelated profile. Production builds still resolve their bundled imports.
The browser benchmark harness refreshes public application images from the
verified resolver on each run; existing public copies do not establish artifact
identity and cannot bypass a missing or rejected package. Explicit SourceOnly
builds retain
their snapshot, syntax, and fallback-denial checks.

Browser binary dependency audits parse authored JavaScript and TypeScript,
including nested source directories. App-root `test-results/` and
`playwright-report/` are reserved for generated browser evidence and are
excluded from that scan. Trace resources can contain network response bodies
saved with MIME-derived extensions; they are not browser source inputs.
Malformed authored modules still fail the audit, with their file path in the
parse error.

The standalone MariaDB demo and MariaDB test images run `mariadbd` as the
`mysql` account (uid/gid 101). Their writable `/var/lib/mysql` directories are
therefore serialized as `101:101` with mode `0775`; `/tmp` remains a
root-owned `01777` sticky directory.

Generated VFS images are `.gitignore`d rather than committed. The normal local
build uses the supported package recipes and content-addressed source cache,
then publishes a validated projection into `local-binaries/source-only-v1`.
It has no remote prebuilt-binary fallback. `./run.sh browser` prepares that
projection before starting Vite. Serving an image's lazy assets over HTTP at
runtime is a separate operation from resolving a package for a local build.

### Building VFS images

Package-backed image recipes resolve their declared dependencies rather than
reading another package's source/build side effects. The disabled legacy
`python-vfs` recipe, for example, consumes CPython's `python.wasm` and
`python-runtime.zip` closure. These compatibility recipes are excluded from
staging. For the active browser
products, use the local DAG command in
[Package Management](package-management.md#local-dag-build); it selects the
product manifests and every transitive package input before invoking a
builder. Individual legacy image targets remain available for focused work:

```bash
./run.sh build python-vfs    # Build Python VFS image
./run.sh build shell-vfs     # Build Shell VFS image
```

The main shell target resolves the canonical `packages/registry/shell` package
into `local-binaries`; it does not invoke another package's source tree or
fbDOOM build directly. The package recipe restores the exact package-built
platform rootfs, adds the package-owned shell demo data, and serializes one
image. The shell declares 512 MiB of logical space and 65,536 inode slots,
and the build requires at least 32,768 slots free after composition. In a
stored computer, `df -i /` reports the entry limit and `df -k /` reports the
block limit. Browser storage quota and runtime memory can impose separate
limits. Bash and `login` are embedded boot inputs. `sudo-lite`, upstream `sudo`,
and the ordinary command set retain authenticated package-backed lazy outputs
that resolve through the normal VFS path on first use.
The command set includes jq 1.8.2 at `/usr/bin/jq` (also `/bin/jq`),
with its bundled Oniguruma regular expressions and decimal-number support.
Its executable stays lazy until first use, including for commands such as
`printf '%s\n' '{"answer":42}' | jq '.answer'`.
PHP 8.5.13's CLI is also a lazy executable at `/usr/bin/php` (with a
`/bin/php` alias). Running `php -r 'echo 6 * 7, PHP_EOL;'` fetches it on
first use. The shell also carries GD as a lazy PHP extension at
`/usr/lib/php/extensions/gd.so`. Run `php -d extension=gd.so --ri gd` to see
its PNG and JPEG support. PHP 8.5 includes OPcache in the executable, with
caching disabled by default. The PHP-FPM images explicitly enable its file-cache-only mode
because cross-process shared-memory caching remains unsupported.
Their cache tree is owned by the PHP-FPM worker account (`nobody`), so
workers can update prewarmed entries and cache new scripts. CLI caching
stays disabled in these images: terminal commands run as `maker`, which
does not own the server cache. To enable CLI caching, explicitly select
a separate writable directory with `-d opcache.enable_cli=1` and
`-d opcache.file_cache=/path/to/your/cache`.
Composer 2.10.3 is a separate lazy archive at `/usr/bin/composer`
(also `/bin/composer`). Its package pins the upstream signed PHAR by SHA-256
and carries the PHAR, curl, and zip PHP extensions. The launcher enables those
extensions for Composer only; invoking `php` keeps its normal configuration.
The archive and PHP executable remain deferred until used. For example,
`composer dump-autoload --no-plugins --no-scripts` generates an autoloader for
a local project. PHP-FPM is not installed by these declarations.
`./run.sh build shell-vfs` builds the declared package closure; `run.sh` has
no `--fetch-only` option.

Shell-derived packages consume that resolved image as a declared dependency.
Their builders preserve capacity, ABI identity, package-backed lazy transports
and seals, and record the exact shell digest and byte count in their own
metadata. A revision bump on the shell therefore changes the cache key of
`web-stack-vfs`, `lamp`, and `wordpress` (and through them
`wordpress-family-vfs`) through the normal dependency graph.

Hosted GitHub Pages publication is disabled, and package activation does not
dispatch a deployment. The normal `run.sh browser` path and pull-request browser suite
remain active consumers of the same package-built VFS products. Re-enabling a
hosted site requires separate review and fresh package-backed deployment
evidence; an older hosted site is not evidence for the current source or
package index.

The dormant source-rootfs and eager closed-selection implementations
remain diagnostic and historical recovery plumbing. Normal browser startup,
package staging, and active continuous integration do not invoke them. Retired
lazy formats do not gain compatibility shims.

### Adding a new VFS image

1. Create `images/vfs/scripts/build-<name>-vfs-image.ts` — import helpers from `vfs-image-helpers.ts`
2. Create `images/vfs/scripts/build-<name>-vfs-image.sh` — shell wrapper that runs the TypeScript script
3. If the image is consumed by Kandelo, add a tracked
   `packages/registry/<image>/<name>-demo.json`, list it in
   `TRACKED_DEMO_CONFIG_SOURCES`, and install it from the image's manifest
   with `/etc/kandelo/demo.json f 0644 src=<that path>`
4. If the image is consumed by the Kandelo UI, expose it through a gallery
   manifest, preset, or direct `vfs` URL so the UI can fetch the `.kandelo-disk`
   image and boot it; the UI reads presentation metadata from the image with
   the image writer module (`KandeloImageFs`) before booting it
5. Add a build target in `run.sh`

The shared helpers in `vfs-image-helpers.ts` provide:
- `writeVfsFile(fs, path, content)` / `writeVfsBinary(fs, path, data)` — write files
- `ensureDirRecursive(fs, path)` — create directory trees
- `symlink(fs, target, path)` — create symlinks
- `walkAndWrite(fs, hostDir, mountPrefix, opts?)` — recursively walk a host directory into the VFS
- `saveImage(fs, outFile)` — export through the Rust writer, check headroom, capacity and Wasm artifacts, compress, and write the image to disk

## Vite Configuration

```typescript
// vite.config.ts
export default {
  server: {
    headers: {
      "Cross-Origin-Opener-Policy": "same-origin",
      "Cross-Origin-Embedder-Policy": "require-corp",
    },
  },
};
```

### Local SourceOnly development

`./run.sh browser` is the normal development entry point. It runs or resumes
the complete local SourceOnly DAG, exports its validated
`local-binaries/source-only-v1` projection to Vite, and starts the development
server. It does not fetch a browser binary index. Unchanged package and
product nodes are reused from the content-addressed
cache.

The development server reads VFS products directly from that projection. The
authenticated VFS group below belongs to production output and is generated
only when building a deployable directory-scoped distribution.

### Directory-scoped production hosting

The Vite preview server preserves the built service worker's authenticated
VFS manifest cache version while applying its local CORS proxy configuration.
Replacing a build at the same URL therefore updates the worker and retires
its previous scoped lazy-asset cache. Saved computers and other deployment
scopes are not cleared by this cache rotation.
Browser startup waits for worker updates before resolving catalog manifests,
so the new catalog cannot race the previous worker's cached group.

The standalone [`apps/spacefast-cors-proxy`](../apps/spacefast-cors-proxy/README.md)
implements the Playground proxy protocol for Spacefast Functions,
including the range alias used by this browser app. Its production entry uses
ordinary Spacefast Fetch as an explicitly approved workaround: live testing
on 2026-10-15 found that Spacefast rejects the original pinned TCP transport.
URL validation still rejects private IP literals, local host names, credentials
and self-targets, and redirects return through that validation. DNS resolution
and connection-time private-network protection belong to Spacefast in this
mode. Kandelo cannot prevent DNS rebinding; the platform's protection has not
been verified. The optional pinned transport remains available in the core
and covered by local TCP/TLS fixture tests. The entry uses the Space's database
for per-identity token buckets matching Playground's 1,000-token capacity and
100/minute refill. A native PHP Function verifies Spacefast's guest/account
identity and issues a signed, proxy-scoped quota token. Browser transports
persist it on the app's origin, so a separate proxy needs no third-party
cookies. This changes the abuse boundary: new guest identities can get fresh
budgets, unlike Playground's per-IP policy. SQL and PHP are locally tested;
a private live diagnostic verified guest issuance and a proxied fetch.
The existing v9 deployment retains the earlier shared fixed-window limiter.
The app's build command can select this proxy explicitly, and its packager
can colocate the app and `/cors-proxy` in one Space. A live Chromium check on 2026-10-15 verified a guest `curl`
request through the same-origin proxy with HTTP 200 and exit status 0. The live
serving path requires the range alias, omits HEAD Content-Length, and did not
preserve the worker's CORS origin grant in private-Space probes. See that app's
README for commands and the precise scope of validation.
The packager applies isolation headers to document URLs and worker scripts,
including clean document aliases. It leaves large binary downloads on
Spacefast's static serving path: custom isolation headers on files above
100 MiB cause `response_headers_unservable` during finalization.

A production build owns one normalized absolute deployment prefix. Build and
host the output with the same value: output built with `VITE_BASE=/a/` must be
served at `/a/`, and output built with `VITE_BASE=/candidate-b/` must be served
at `/candidate-b/`. A completed build is not freely relocatable, and
`base: "./"` is not a supported substitute for choosing its public path.

`./run.sh build-browser [--base /prefix/] [--out DIR] [--cors-proxy URL] [--signalling-url URL] [--usage-stats-url URL]` performs every step
below for one prefix (default `/`, output `apps/browser-demos/dist`) and
fails if the output lacks `index.html`, `service-worker.js`, the VFS
group, or `signalling/piplet.php`, or contains the private product map.

`--cors-proxy` sets the production `VITE_CORS_PROXY_URL` explicitly inside
the clean development shell. It accepts an absolute proxy prefix or a
same-origin prefix such as `/cors-proxy?url=`. Both endpoint flags override
their exported `VITE_CORS_PROXY_URL` / `VITE_KANDELO_SIGNALLING_URL`
variables. When neither a flag nor its exported variable is set, Vite can
load that value from its normal `.env` files. Without a proxy override, the
existing Playground production default is retained. Spacefast deployment is
optional: the reusable `node scripts/deploy-spacefast.mjs --space ORIGIN` prepares
the combined bundle; `--publish` explicitly publishes it and `--dry-run`
runs local CLI checks instead. The target has no saved default. See the
[deployment guide](../apps/spacefast-cors-proxy/README.md#combined-kandelo-site).
A normal build never publishes or signs in.

`--usage-stats-url` turns on anonymous usage counting for that deployment;
without it the bundle has no collector URL and sends nothing. The value must
be a same-origin path. The build then also ships the portable PHP collector
at `usage-stats/collect.php`, so a WP Cloud deployment uses
`--usage-stats-url usage-stats/collect.php`; the Spacefast script's
`--usage-stats` flag uses its `/usage-stats` Function instead. Only the flag
enables counting: an exported `VITE_KANDELO_USAGE_STATS_URL` is ignored, so
a stray environment cannot start collection. Counting keeps daily totals of
catalogued events and no identifiers, and stays off for visitors who send
Global Privacy Control or Do Not Track or who turn it off in the Help dialog.
[`apps/usage-stats`](../apps/usage-stats/README.md) documents the events,
privacy rules, storage and validation.

The SourceOnly local DAG described in
[Package Management](package-management.md#local-dag-build) is the canonical
way to build the registered VFS products. Produce
`local-binaries/vfs-group` and its private product map, then pass both explicit
paths to each production build:

The group producer pins one SourceOnly authority and captures, verifies and
stages one body at a time. Each capture is limited to 512 MiB (callers may
select a smaller budget); the complete on-disk deployment may be larger.
When reusing a group, compare it within the total byte count verified from
its manifest, rather than applying the per-capture memory ceiling to disk.
Only byte counts and hashes remain in the manifest inventory. Every lazy
body must match its image's size and archive digest before the completed
group and private map are published. A failed capture removes unpublished
staging and preserves the prior generated outputs.

```bash
export WASM_POSIX_RESOLUTION_POLICY=source-only-v1
export WASM_POSIX_SOURCE_ONLY_BINARY_ROOT="$PWD/local-binaries/source-only-v1"
npx tsx scripts/build-local-vfs-asset-group.ts \
  "$PWD/local-binaries/vfs-group" \
  "$PWD/local-binaries/pages-vfs-products.private.json"
export KANDELO_PAGES_PRODUCT_MAP="$PWD/local-binaries/pages-vfs-products.private.json"
export KANDELO_PAGES_VFS_ASSET_GROUP_DIR="$PWD/local-binaries/vfs-group"

VITE_BASE=/a/ npm --prefix apps/browser-demos run build -- \
  --outDir "$PWD/build/a" --emptyOutDir
VITE_BASE=/candidate-b/ npm --prefix apps/browser-demos run build -- \
  --outDir "$PWD/build/candidate-b" --emptyOutDir
```

Vite authenticates and copies the complete group beneath the owning output as
`vfs-groups/release-1/`: manifest, every registered image, and every lazy
asset those images reference. The private map is not published. Changing the public group path
requires regenerating the complete manifest/images/assets handoff, updating
the private map to its new manifest path, and rebuilding the distribution.
Never move a group within an already completed build. Its complete group must
remain beneath the owning prefix; moving only an image or asset also breaks
the authenticated inventory.

Every lazy address names its package-mirror path, so it maps to an asset
by rule: the shell's SDK archive, `kandelo-lazy:programs/wasm32/kandelo-sdk.zip`,
maps to `assets/programs/wasm32/kandelo-sdk.zip`, and its LÖVE examples
archive, `kandelo-lazy:programs/love/share/love-examples.zip`, maps to
`assets/programs/wasm32/love/share/love-examples.zip`, preserving the
package's runtime-file location. An address outside that grammar is
invalid.

Each output places `service-worker.js` at its prefix root. The bootstrap
registers that exact script with its own script-directory scope (`/a/` or
`/candidate-b/`). Servers must not grant a broader scope with
`Service-Worker-Allowed`: one worker must never control `/` or a sibling
deployment. Bridge authority, cookie jar, cross-origin-isolation retry marker,
and lazy VFS cache are separately namespaced by registration scope. Restarting
one worker restores only that prefix's durable state. The Kandelo theme is the
intentional origin-wide exception because it is ordinary `localStorage` UI
preference state, not machine, bridge, cookie, retry, or VFS state.
Within one scope, that bridge authority and cookie jar are further split per
machine by its SW-minted name — see [Multiple machines under one service
worker scope](#multiple-machines-under-one-service-worker-scope) — so
restarting one worker restores every machine that scope was hosting, each
from its own persisted record.

The production coexistence scenario has been measured in Chromium with `/a/`
and `/candidate-b/`: both shells booted, Vim materialized from each prefix's
own lazy cache, and restarting/updating `/a/` left `/candidate-b/` usable and
unchanged. This is evidence for that scenario, not a claim that every browser,
host configuration, or arbitrary prefix pair was exercised.

A lazy body rejected by native size or SHA-256 validation is a failed
download entry and a `vfs-integrity` host diagnostic. If the rejected body may
have come from a cache, the kernel reloads it once through the service worker,
evicting only its exact entry in the current scope's lazy cache, and the read
waits for the reloaded body. If that body is rejected too, the read fails with
an explicit `EIO`, and a later explicit read reloads it again. None of this
requires clearing the browser profile or deleting another deployment's caches.

An unresolved failed download remains visible ahead of active transfers until
it is dismissed or a new attempt updates its state. Switching/remounting the
UI restores failures from the authoritative summary; it does not acknowledge
them. Dismissing one failure does not suppress a later rejection of the same
asset. Replacing the machine clears the previous machine's failure state.
Transport failures retain their actual HTTP or native byte-bound
cause, and a byte-bound failure ends the transfer with `EFBIG`. No oversized
bytes reach the kernel. Because an oversized response may be an earlier build
held in the browser's HTTP cache (lazy URLs carry no version), the kernel
resolves it once more with `cache: "reload"`; if that response is oversized
too, the failure is terminal for that machine's transport slot.

If one prefix retains a stale worker, unregister only that exact registration
from a page on the same origin, then reload that prefix:

```javascript
const selectedScope = new URL("/a/", location.origin).href;
for (const registration of await navigator.serviceWorker.getRegistrations()) {
  if (registration.scope === selectedScope) await registration.unregister();
}
location.assign(selectedScope);
```

Do not clear all origin storage: that would erase sibling deployment state and
the origin-wide theme preference instead of repairing the selected owner.

During development, `@binaries/...` imports can resolve to canonical package
members outside the checkout. Vite's directory allow list is only transport
plumbing: a pre-serving guard permits the exact regular files approved by the
binary resolver and rechecks their real paths on every request. Other program
cache entries, source-cache files, symlink escapes, malformed filesystem URLs,
and descendants created by replacing an approved file with a directory receive
HTTP 403. Production builds emit ordinary bundled assets and do not expose the
local package cache.

With `WASM_POSIX_RESOLUTION_POLICY=source-only-v1`, the browser build also
requires `WASM_POSIX_SOURCE_ONLY_BINARY_ROOT` to be a normalized canonical
absolute directory. Its fixed
`.kandelo/source-only-program-projection-v1.json` authority is capped at
16 MiB and embeds the selected `kandelo-program-packages-v2` projection plus
sorted package nodes and their materialized member mode, size, and SHA-256.
The resolver validates exact node ownership and the complete owning package
closure. It does not fall back to `local-binaries`, fetched/indexed binaries,
the ordinary compiled cache, or an installed host package.

SourceOnly materializations are regular files and may be replaced by a later
producer run. Vite therefore captures its authored kernel, rootfs, and program
request batch against one parsed aggregate authority, and copies the verified
bytes into a private immutable temporary directory. The complete retained set
is limited to 512 MiB before allocation. Before each capture it checks the
authority's file identity (device, inode, size, mtime, ctime): when a partial
or local build has replaced the projection, the next request parses the new
authority, drops the old generation's retained members, and invalidates their
Vite modules, so a running dev server serves the rebuilt members instead of
failing each one as "member size is A, expected B" until it restarts. A batch
never mixes two generations, and content-addressed URLs already handed out
keep serving the bytes they named.
Development streams those snapshots from a content-addressed virtual endpoint;
production emits the same snapshots as normal Rollup assets. Exact optional
mirror globs are rewritten through that boundary, while package-output and
public artifact globs are forced absent instead of becoming fallback tiers.
Array-valued globs are rejected before Vite because the browser binary scanner
admits only one exact scalar path per request. SourceOnly also gives Vite a
private snapshot of the commit-bound authored static-file allowlist in
`public/`; every other ambient file is denied in development and omitted from
production regardless of its suffix. The snapshot directory remains owner-only
(`0700`), while its static files use `0644` because Vite preserves those modes
when copying them into the production output. This lets a web server running
as another user read the deployed service worker and other public files.

Native lazy archive activation supports ZIP. Generic gzip, tar and zstd
activation from the former TypeScript filesystem is not implemented; boot
image zstd decoding remains a separate transport operation. Browser worker
builds inline their dynamic imports, while source-level dynamic imports stay
lazy in the shared and Node.js paths. Browser workers trade some initial
parse and download size for an emitted bundle that cannot depend on an entry
after Vite removes its synthetic exports. The production graph guard
rejects every static or dynamic edge back to a stripped entry, including a
binding-free static edge that would still evaluate the stripped entry.

Optional php, SQLite, and benchmark inputs still depend on ambient build
outputs and are therefore rejected under SourceOnly; the supported root build
inputs are `main`, `kandelo`, `program-compatibility-test`, and
`program-policy-test`.
The configured SourceOnly root remains the only external filesystem root in
Vite's allow list, and direct `/@fs/` requests for its members remain forbidden.
Other pathname resolver APIs validate the named file and artifact policy
against one stable descriptor read, but the returned path remains a
point-in-time result; callers that retain a path across producer runs must
resolve it again.

## Known Limitations

### Historical GL query reply storage

The old WebGL bridge kept GL query replies heap-owned before copying them to
the caller. Its claim of a V8 stack-reply visibility failure stayed
[suspected and unreduced](../tests/runtime-workarounds/V8-GL-HEAP-QUERY-REPLY/entry.md);
the entry was retired with the bridge by the Rust GPU switch.

### Hosts without a GLES renderer

Kandelo's EGL/GLES 2 driver runs in the guest process, and its commands run
on the WebGL 2 of a kernel-owned GPU worker, on Node and in the browser. Node
has a renderer only when the embedder passes `kgpuWebGL2Factory`; a browser
has none when WebGL 2 context creation fails in the GPU worker, and a
deployment that does not serve the GPU executor has no GPU worker at all.
The kernel then answers kgpu context creation with `ENODEV`, and
`eglInitialize` fails with `EGL_NOT_INITIALIZED`, the EGL 1.5 section 3.2
error for a display that cannot be initialized (Mesa reports the same when
no driver loads). Node and browser report it identically. No software
renderer, placeholder surface or zero config list is substituted. KMS
dumb buffers do not need a renderer: a memory-group process still makes
them, and flips complete on the kernel worker's timer vblanks.

### SharedArrayBuffer restrictions
Chrome rejects SharedArrayBuffer-backed views in `TextDecoder.decode()` and `crypto.getRandomValues()`. Always copy to a temporary non-shared buffer first.

### No external raw sockets
Browser sandboxing prevents Kandelo from listening on real network ports or opening raw TCP/UDP sockets to arbitrary external peers. Local loopback sockets and `LocalVirtualNetwork` listeners are virtual sockets inside the browser session, so Kandelo machines can still communicate with each other using POSIX UDP/TCP. Browser-facing HTTP server demos use a service worker to intercept HTTP requests and inject them as kernel TCP connections via the connection pump.

Outbound internet traffic leaves through the fetch and TLS bridges, which the guest sees as a NAT link: `eth0` is `10.0.2.15/24`, internet streams report that address from `getsockname`, and DNS names resolve to made-up addresses in `198.18.0.0/15`. The link carries TCP only, so a UDP datagram for anywhere beyond the machine fails with `EHOSTUNREACH` (see [architecture](architecture.md)).

### Purpose-checked browser peer connections

The network panel can also consume optional
[package-declared offer and join procedures](package-sessions.md). Hosts choose
an optional activity and its setup, then create a typed invitation in the
same form that creates a room. Existing rooms can be kept or replaced, and
the panel also offers Leave. Rooms suggest editable, playful random names.
Creating an invitation opens a separate active-session dialog and attempts
to copy its final link; Copy link and Change activity remain available there.
The dialogs keep a stable responsive frame with a scrolling body. The
session name precedes activity and status, with vertical space around
prominent status cards. Descriptions
and package details are collapsed under About this activity. Package-declared
warnings appear only for the selected activity, data source, menu choice or
level; selecting a different option removes the old warning. The
invitation preview applies the same saved preference or Kandelo Dark default before host setup,
so it does not change palettes when the app mounts. New
invitations include bounded display details so recipients see activity and
host settings, participant prompts and acquisition hints even before host
initialization finishes. Controls remain disabled until those details match
the installed package. Older links populate their prompts after boot. A
prominent readiness card explains the wait before joining. Copy confirmation
and data-transfer progress use the same card, with actual received bytes,
a percentage and a progress bar during transfers. A replacement prepares its data before cancelling the
previous activity's owned terminal family and awaiting its workers; other terminals still require
their own shutdown. Declared data dependencies can be sent over
WebRTC or supplied as acquisition hints and verified local-file choices.
Doom and Quake offer pinned shareware/free data or a file picker even on a
bare shell. Their starting-level pickers use catalogs from pinned data or
bounded directory inspection of an uploaded WAD/PAK. Freeciv uses its bundled data and native pregame lobby. Service
images can share their running website or database; those invitations select
the standard shell client image and omit the server’s demo profile.
An actual framebuffer owner also enables the Demo view on a shell-only
profile, so these activities can display their output without a game profile. Recipients provide
their own participant settings and explicitly join before their copy starts
in a fresh terminal. These declarations are installed package runtime files;
the browser does not hardcode termchat or Doom launch commands. Activity links
defer the selected image's shell auto-command and init target while preparing
its resources. KMS activities mount and measure a real scanout before launch;
they become visible when the guest acquires the display device.

Network sessions carry IPv4 multicast as well as unicast and broadcast, so
[termchat](../packages/registry/termchat/README.md) can discover other running instances and exchange
messages/files through ordinary guest sockets. Membership and filtering stay
in the kernel. This does not expose raw physical LAN sockets to browser code.

The Kandelo app's dock has a network button for **network sessions** between
independent computers that are already running. Creating a session makes this
computer the host of a `10.89.0.0/24` link (`10.89.0.1`) and shows an invite
link carrying a random room token, the session's name, and the machine the
host runs (its `vfs` image and `profile`, as a Share link names them), never
the fragment where startup scripts travel. Opening the link boots that machine
and opens the panel with a Join button; joining always waits for that click, because it shows the hosting
computer this computer's network address. A session admits up to 31 joiners;
the host forwards their traffic in its dedicated kernel worker, and the panel
lists the computers and addresses the worker reports. Booting another machine
or leaving ends this computer's part in the session, and a host leaving ends
it for everyone, with the reason shown. Multiplayer games use the
packages' session activities in the Kandelo app instead.

Both use `purpose: "network-activities-v2"` peer connections, including a
separate reliable `activity-data-v1` channel for explicitly offered data
and `activity-offers-v1` for bounded host activity discovery. A joined
client’s Change activity menu uses only alternative host offers, omitting
its current activity and hiding the button when none remain. New session
separately opens local hosting choices and replaces the client’s room. See
[invitation compatibility and discovery](package-sessions.md#invitation-compatibility-and-discovery).
This channel never exposes a general guest-file read service. The main thread transfers
framed bytes between RTC channels and bounded native MessagePorts. Guest
programs use ordinary IPv4 UDP and TCP sockets; DNS names `host` and
`peer-N` resolve through the worker's segment membership, and broadcasts
reach every computer in the session, so LAN discovery works: in Chromium, a
joiner's `fbdoom -localsearch` finds the hosting computer's server, and
TyrQuake's own menus find each other: on the Quake machine, Multiplayer →
New Game on one computer and Multiplayer → Join a Game → Search for local
games on another list and join the game, with no restart, even though Quake
was already running when the session started. (Upstream TyrQuake 0.71 never
registers its network console commands, so New Game could only start a
one-player game that never listened; the package's
`0005-register-network-console-commands.patch` registers them.) A LAN game
should run as a private server (`fbdoom -privateserver`): the browser's
internet egress carries TCP only, so UDP to Doom's internet master server
fails with `EHOSTUNREACH`, and fbdoom stops with a fatal error when its
registration send fails. The Doom game session activity
(`packages/registry/fbdoom/sessions.json`) starts the host as `fbdoom
-server -privateserver -nodes N` (plus `-deathmatch` or `-altdeath`), so
the host plays and the game starts once N players have joined. While it
waits, each computer shows chocolate-doom's waiting room on its display (who
has joined, drawn with Doom's font, since fbDOOM lacks the textscreen
library upstream uses): the host can press Space to start sooner with
whoever is there, and Esc quits. Players join with `fbdoom -connect host`;
from a terminal, `fbdoom -autojoin` instead searches the session by
broadcast and stops with "No server found on local LAN" when none answers.
The activity sends the host's WAD to each player, so all computers load the
same game data. Node runs the same segment over paired native ports; its
built-in runtime has no WebRTC API, so creating RTC links remains a browser
adapter capability.

Computers find each other through the signalling piplet's rooms. The
development server relays the real `apps/signalling/piplet.php` same-origin
at `<base>__kandelo_signalling`, run by PHP from `apps/signalling/tools.nix`
(or `KANDELO_SIGNALLING_PHP`, or `php` on `PATH`). Production defaults to
the same-origin `<base>signalling/piplet.php`: a build for `/kandelo/` uses
`/kandelo/signalling/piplet.php`. Override it with
`VITE_KANDELO_SIGNALLING_URL` when building; serve a
cross-origin endpoint with CORS. For example:

```bash
VITE_KANDELO_SIGNALLING_URL=/custom/piplet.php ./run.sh build-browser
```

The build forwards this deployment setting into its isolated dev shell.
The endpoint is embedded in the browser bundle; changing it requires a rebuild.
`build-browser` includes a copy of the PHP piplet at
`signalling/piplet.php` in the output directory. Serve that path with
64-bit PHP 8.3 or newer, and make its directory writable by the PHP server
user: the piplet stores session state by replacing its own file. Static-only
hosting cannot execute the included piplet; use a separately hosted PHP
endpoint and the URL override in that case. Replacing the deployed piplet
with a fresh build clears its active sessions.
If the endpoint is unavailable, session creation or joining reports the request
failure in the panel.

The Spacefast combined build includes a TypeScript implementation at
`/signalling`. Pass `--signalling-url /signalling` to `build-browser` to set
`VITE_KANDELO_SIGNALLING_URL` inside the clean build shell. Both computers
must be admitted by the Space's access settings. The endpoint uses MySQL
conditional updates for atomic matching across workers, preserving the PHP
session/room protocol and limits. It shares neither state nor request budget
with `/cors-proxy`. Packaging omits the portable PHP piplet from the
Spacefast output and leaves the original static build intact for WP Cloud.
See [Spacefast signalling](../apps/signalling/spacefast/README.md)
for storage, tests and hosting boundaries. Guest traffic still uses the peer
link; hosting signalling on Spacefast supplies no TURN relay.

WP Cloud remains a supported static host: build with
`--signalling-url /signalling/piplet.php` and keep serving the portable PHP
piplet there. An omitted `--cors-proxy` retains the production Playground
proxy; an explicit URL can instead select a standalone Spacefast proxy.
The separate-site layout is experimental: browser tests cover the protocol,
but Spacefast's live cross-origin serving layer has not been verified.
Build that separate worker with repeated `--allow-referer` origins for every
approved app (including a WP Cloud app's origin if desired). It requires actual
Referer admission as well as CORS grants; absent or unapproved Referers are
403 before upstream work. Preflight uses the approved Origin. These headers
are forgeable by non-browser clients, so the admission rule does not replace
rate limiting or deployment access controls. The worker's durable budget is
a 1,000-token bucket per verified guest/account identity, refilling 100 per
minute. Clearing the guest session and token can obtain a fresh identity;
this is weaker against quota evasion than Playground's IP-based policy.
Same-origin deployment uses Spacefast cookies to verify identity; a separate
proxy issues a narrow signed token that persists on the app's origin, so
third-party cookies are unnecessary. A configured trusted classification
header can enable Playground's search-engine exclusion; none is assumed.
See the
[standalone proxy recipe](../apps/spacefast-cors-proxy/README.md#separate-proxy-site)
for configuration, cross-origin hosting boundaries and the upstream comparison.



UDP uses an unordered channel with zero retransmissions; directory control is
ordered and reliable. The payload cap is the lesser of 65,507 bytes and the
negotiated SCTP ceiling minus 16 bytes. Oversized sends return EMSGSIZE and a
full worker-side bridge returns EAGAIN; admitted UDP can still be lost under RTC
congestion or remote socket closure. Each bridge direction caps pending storage
at 128 frames and one MiB. Membership and control messages are bounded, source
addresses are checked against link ownership, and disconnect removes remote
bindings and routes. Local Chromium checks demonstrate actual guest Netcat
messages in both directions and between joiners, plus two-player Doom and
TyrQuake with both players behind a separate forwarding host. Visible Chromium
checks used the normal browser launch and real PHP signalling server. These
runs require the local loopback ICE fixture: Chromium's loopback launch
flag plus a test-only microphone permission grant in every browser
context, including contexts opened from invitation links. The flag alone
does not expose the loopback interface through Chromium's candidate
filter. No media is captured, and the app does not request this grant.
These checks enable local loopback routes; default ICE failed to find a direct
route in the first visible check and reported that boundary. A Linux network lab
verifies a computer on another network joining with STUN only
(`apps/browser-demos/test/network-lab/`, run with its `run.sh`; it needs Docker,
which on macOS supplies the Linux VM). Each Chromium sits in its own home
network behind its own NAT router, which masquerades the home behind one public
address and drops unsolicited inbound traffic as a household router does; the
only route between the homes is through both NATs, and the only ICE server is
the lab's STUN server. The test checks that each side's selected ICE route is
the other router's public address with nothing relayed, then carries a guest TCP
stream across it. Networks STUN cannot cross (symmetric NATs, which need a TURN
relay), real internet paths between computers, long-duration games, and
Firefox/WebKit guest runtime behavior remain unverified. See the dated
[design and validation record](plans/2026-10-06-webrtc-guest-udp.md).

`web-libs/kandelo-session/src/peer-connection.ts` owns reusable WebRTC
connection setup. A consumer declares a purpose and named data channels with
their delivery options. Optional message chunking is available only for
reliable, ordered channels; raw channels preserve their declared delivery
semantics. This connection API does not itself connect guest sockets.

Connect codes retain the `kandelo1:` prefix and contain a bounded, UTF-8
base64 JSON envelope with SDP, offer/answer type, purpose and channel labels.
Codes are capped at 64 KiB. A different purpose or channel set is rejected
before creating a connection. Old codes without a purpose must be recreated;
there is no legacy compatibility path.

ICE gathering waits at most three seconds before emitting the candidates
available so far. The default servers provide STUN, with no TURN relay;
failure to find a direct route is reported explicitly. Consumers may supply
their own ICE servers. The Kandelo app takes its network sessions' ICE
servers from `VITE_KANDELO_ICE_SERVERS` when it is built or served: a JSON
array in `RTCIceServer` form, up to 8 servers with `stun:`, `stuns:`, `turn:`
or `turns:` URLs and an optional username and credential. A malformed list
fails the session with its reason rather than falling back to the public
defaults, and a deployment that wants peers behind symmetric NATs to connect
names a TURN server there. Missing channel arrival is bounded to 30 seconds after
ICE connects; the manual answer exchange has no deadline. Cancellation closes
pending channels and connections.

The network panel adds a short troubleshooting hint to peer connection
failures and connection timeouts. On detected macOS it points to System
Settings → Privacy & Security → Local Network; on Windows it points to the
browser's Windows Firewall entry. Other platforms get a general reminder
to check both peers' browser permissions, VPNs and firewalls. Platform
detection is best effort (including iPadOS identifying as a Mac); hints do
not inspect permission state or establish the cause of a failure. Invalid
invitations and signalling-server errors retain their own messages without
these peer-link hints. No permission prompts or media access are requested.

#### Chrome local-network connection failures on macOS

Local sessions involving Chrome can fail even after the browsers exchange
valid connection details and have Local Network permission. On macOS 27.2,
Firefox 159 hosting and Chrome 156.0.8078.81 joining reproduced this on the
same Mac. The panel reports a failed peer connection; the mention of an
unconfigured TURN relay does not establish that a relay is needed for the
local session.

The failure also reproduced in a standalone WebRTC test containing no
Kandelo code. In one local-only attempt, Chrome reported 140 UDP send
errors (`ERR_CONNECTION_RESET`) on the peer socket, and a capture of that
socket's loopback traffic contained no outgoing Chrome checks. Ordinary
local HTTP and a local STUN request/reply test succeeded. Changing browser
profiles, avoiding `.local` names, and adding an explicit Chrome Helper
firewall rule did not reliably restore peer connections. The exact cause
and any involvement of the firewall or VPN remain unconfirmed.

Firefox hosting with Safari joining is a tested alternative on this Mac.
Native Firefox 159 and Safari 27.2 passed five standalone connection tests,
three completed Kandelo session checks, and guest TCP transfers in both
directions. A separate test in the user's usual Firefox and Safari windows
also exchanged messages successfully. These are bounded local checks, not
proof for every browser profile, physical network, or long-running game.
The firewall remained enabled and the VPN connected during these Safari
checks. This observation, recorded on 2026-11-04, does not require changing
Kandelo's ICE servers or disabling browser or system security settings.

Close and failure subscriptions expose established connection teardown.
Late failure subscribers receive the recorded connection error once, so an
ICE failure during an asynchronous consumer handoff is not lost. An orderly
close does not report a connection failure.

Session sharing, which declares its own reliable, ordered and chunked
channels as the `migration` purpose, is not yet on main; it lands with
the session-sharing work in #1372.

`apps/signalling/piplet.php` and `apps/browser-demos/lib/peer-signalling.ts`
carry the offer and answer as opaque connect codes. The server does not
interpret purpose or carry guest traffic. Two shapes share one store:

- A **session** pairs two computers under a human-chosen name. The name
  grants access to its codes; sessions expire after ten minutes and are
  bounded to 256 stored sessions, with a 64 KiB limit per code.
- A **room** matches many computers to one host under a random 20-64 letter
  token. Joiners post offers under the token; the host collects waiting joins
  on each heartbeat and answers or refuses each one. Only the host may
  answer, refuse or close, proven by a random key in the
  `X-Kandelo-Host-Key` header that never leaves the hosting computer; the
  piplet stores only its SHA-256. A room expires 60 seconds after its last
  heartbeat and an unanswered join after 120. Rooms, waiting joins per room,
  names and the whole store are bounded.

Anyone holding a room token can ask to join, and an answered join carries
the host's network addresses, so a token is a capability: share it only with
the people you mean to invite.

### Memory per process
Each process gets a fresh memory layout whose requested initial pages cover the
program's imported minimum memory and low syscall control area; it does not
allocate `maxPages` at spawn. Every process generation receives a newly
constructed `WebAssembly.Memory`, and an exited generation is never reused by a
later process. `maxMemoryPages` still caps each backing's guest brk/mmap growth
and should be tuned for workloads that need large address spaces. Fork
synchronously copies the parent's exact current byte length into another fresh
backing so its observable `memory.size()` and accessible address-space boundary
match the parent before any asynchronous Worker launch work can yield. Before
constructing that backing, fork synchronously checks both live capacity and
the retired-generation count and byte thresholds. When retired generations
fill those thresholds, the forking thread stays parked in `fork` and waits
for room, then checks its parent generation and copies with no yield in
between; waiting between the check and the copy would let another parent
thread invalidate the fork-time snapshot. Fork, exec and spawn reach `EAGAIN`
only when admission cannot recover by a deadline; see
[Process memory reclamation](#process-memory-reclamation).

Browser `Worker.terminate()` is not treated as proof that a Worker stopped
touching shared memory. Cooperative exit and exec publish an exact terminal
message after worker-main returns. Forced paths drop host aliases without ever
recycling the backing. Whole-kernel destroy terminates nested process/thread
Workers before terminating the kernel Worker realm and the Worker supervisor
realm that contains them, which is the final fallback for incomplete
graceful detach.

Teardown first wakes blocked Workers into a cooperative exit instead of
terminating them while they wait. `Worker.terminate()` on a Worker blocked
in an atomic wait leaves it waiting, with its thread and memory unreleased,
on Bun 1.3.3 today; Playwright WebKit showed the same on build webkit-2311
and no longer does on webkit-2359, and released Safari has not been
rechecked. The mechanism is described in
[the terminate workaround page](jsc-terminate-atomics-wait-workaround.md);
the evidence, the standalone reproductions and the removal criteria are in
the registry entry
[`JSC-TERMINATE-ATOMICS-WAIT-LEAK`](../tests/runtime-workarounds/JSC-TERMINATE-ATOMICS-WAIT-LEAK/entry.md).

The browser host also retains a historical Node relaunch delay for process
Workers with unproven retirement. An exact terminal acknowledgment releases
the delay for that generation. See the
[suspected Chromium teardown issue](../tests/runtime-workarounds/CHROMIUM-NODE-WORKER-SETTLE/entry.md).


Audio and framebuffer presentation use independent bounded shared buffers.
A view into kernel or guest memory retains the full address space, even when
only a tiny ring or pixel window is visible. Persistent page and worklet realms
must not become owners of those address spaces: dropping a view or disconnecting
a node does not establish a collection deadline. See the device sections above.

Process exit executes `unreachable` inside a disposable Wasm helper. A
`WebAssembly.RuntimeError` constructed and thrown in JavaScript is still a
catchable host exception. Exec retirement pairs the Wasm trap with an exact
private channel marker. A JS exception can enter libc++'s `noexcept`
handler, which writes to the already-retired syscall channel and permanently
parks the discarded Worker. Import adapters can replace a trap's JavaScript
identity, so the Worker boundary recognizes the marker, skips guest cleanup
that could issue more syscalls, and publishes `exec_retired` before its terminal
`memory_quiescent` message. Committed normal exit also bypasses guest cleanup:
its deallocators cannot use a channel after Rust has recorded exit. The
disposable realm releases the remaining state; pthread exit still releases host-side replication locks for
the surviving process. These terminal paths are shared by Node/Bun and browser
workers.
Workers parked after Rust has recorded exit are woken too. A private exit
retirement marker unwinds them without a second exit syscall or exit message,
preserving the recorded status and parent notification. This covers signal
exits and blocked siblings after `exit_group`, which forced termination cannot
reclaim on WebKit.
Browser main allows up to 15 seconds for the kernel worker's bounded cleanup
phases before terminating its realm; a two-second outer deadline can interrupt
exec retirement, process draining, framebuffer release, or PCM draining.

Teardown also retires every pending futex engine wait before deleting its
registration. Clearing a JavaScript map does not cancel `Atomics.waitAsync`:
the engine retains its promise reaction and process memory, even after Worker
termination. Whole-machine teardown retires all waits; per-process teardown
retires only the selected PID's waits.

Boot image composition loads an image once and reads metadata and capacity from
that same verified writer before applying runtime patches. Separate full-image
readers create several Wasm heaps that coexist until garbage collection, which
is especially costly for the WordPress image on iOS. Composition still runs in
a disposable Worker and returns transferable bytes.

`maxProcessMemoryBytes` is a sampled allocation-admission budget, not a hard
aggregate growth cap: direct `WebAssembly.Memory.grow()` has no JavaScript
callback, so the next process allocation is where the allocator observes and
rejects an over-budget live set.

### Process memory reclamation

No JavaScript API frees a `WebAssembly.Memory`. When a process exits or
execs, Kandelo drops every reference to its memory at an exact retirement
fence, but the engine releases the backing only when its garbage collector
runs, and nothing can request that or learn promptly that it happened. A
build that starts and ends hundreds of processes a second therefore leaves
retired but uncollected memories behind, and each still holds resident
pages, address space or, on WebKit, reservation pool. Kandelo compensates
in three ways. All three depend on timing, which is a platform shortcoming,
not a guarantee: no engine promises when it collects.

- **A turnover pace.** Each retired memory counts against new process
  memory for 50 ms, and new process memory waits while 16 retired memories
  or 256 MiB are counted, so a burst of exits delays the next allocations
  until the oldest retirements age out. It is not a limit on concurrent
  processes. On Node, a
  `make -j18` workload of about 9,000 short processes peaked at 3.4–3.8 GiB
  of RSS with the pace and 4.6–5.6 GiB without it; the waits added up to
  3–5% of the jobs' time, none longer than 50 ms.
- **Collection pressure.** After a retirement, the kernel worker allocates
  one 4 MiB `ArrayBuffer`, coalesced across bursts, which leads V8 and
  SpiderMonkey to collect sooner. Without it the same Node workload was
  OOM-killed in a 6 GiB container within 9 seconds, paced or not.
- **Retrying engine refusals.** WebKit charges every memory's declared
  maximum against a fixed pool (about 38 GiB on macOS, about 6 GiB on iOS)
  and refuses construction with `RangeError: Out of memory` while live plus
  uncollected memories fill it. Chromium refuses past about 125 memories per
  renderer and Firefox past 999, though neither was seen refusing under
  churn. On WebKit the browser host builds each memory in a disposable
  Worker realm; when that is refused, it tries once more in the kernel
  worker, where construction makes the engine collect what that realm has
  dropped. That second try cannot free a memory that an ended process's
  Worker still holds while it is destroyed. If construction is still refused
  while retired memories await collection, Kandelo waits for the next
  observed collection or 50 ms and tries again, for up to 5 seconds, on
  every host. On macOS WebKit with 4 GiB of the pool free, a program that
  starts 200 others in turn met such refusals, and each cleared within
  0.4 seconds. Firefox's refusal is the thrown string `"out of memory"` and
  is recognized the same way.

These shape how a process-memory failure reaches the guest:

| Condition | `fork`, `exec`, `posix_spawn` |
|---|---|
| Pace full | Waits, up to 250 ms |
| Pace still full at its deadline | `EAGAIN` |
| Engine refuses while retired memory awaits collection | Retries, up to 5 s |
| Engine still refusing at that deadline | `EAGAIN` |
| Engine refuses with no retired memory awaiting collection | `ENOMEM` at once: the live processes alone fill the engine's limit |
| `maxProcessMemoryBytes` exhausted by live processes | `ENOMEM` |

Ownership never depends on collection: every generation gets a fresh memory
that is never reused, and timing decides only when a waiting allocation
proceeds. FinalizationRegistry observations end a refusal wait early when
they arrive, but nothing waits for them. Measurements:
[process-memory retirement admission](measurements/2026-12-14-process-memory-retirement-admission.md)
and [retirement RSS](measurements/2026-07-28-process-memory-retirement-rss.md).

### JavaScriptCore garbage collection and blocked workers

The opt-in shared-memory desktop also has a bounded owning-Worker mutex-release
workaround recorded as
[`JSC-GROUP-MUTEX-STORE-STALL`](../tests/runtime-workarounds/JSC-GROUP-MUTEX-STORE-STALL/entry.md).
A standalone JS/Wasm test reproduces contended JavaScript store delays on
Playwright WebKit, with Chromium and Firefox controls. That timing observation
does not establish the cause of every desktop stall; sustained desktop and
resource acceptance remain separate gates. The helper is bound before guest
execution in admitted disposable process Workers as well as the owning kernel
Worker. It imports their existing backing and allocates no linear memory; its
additional per-realm module/instance cost still needs application measurement.

This is a suspected JavaScriptCore behavior with a tagged workaround in
the syscall glue, recorded in the runtime workaround registry as
[`JSC-BLOCKED-WAIT-GC-STARVATION`](../tests/runtime-workarounds/JSC-BLOCKED-WAIT-GC-STARVATION/entry.md)
(evidence, self-judging attempts, draft report). It is not yet a confirmed
WebKit defect: the standalone page below shows helper-thread pinning only
through a manual stack sample, so the cause is a hypothesis that fits every
measurement. It would apply to JavaScriptCore everywhere: Safari on every
device, and Bun. The machine hang and the effect of the workaround are
measured and do not depend on the hypothesis.

A Kandelo process makes each syscall by writing its channel and waiting in
`memory.atomic.wait32` until the kernel answers. The wait stays inside Wasm,
so the worker does not return to JavaScript or its event loop while it
waits. The suspected mechanism is that JavaScriptCore does not release a
worker's heap access during that wait (reading
`WaiterListManager::waitSyncImpl` suggests a `VMBlockingScope`, not a
heap-access release). A garbage collection that began in the worker's VM
before it blocked, for example because `memory.grow` reported more memory,
needs that worker to stop. Under this hypothesis JavaScriptCore hands the
collection back to the blocked thread, so it finishes only when that thread
runs JavaScript that reaches an allocation slow path.

Until then, under this hypothesis, the collection keeps every shared GC
helper thread that joined it. JavaScriptCore has one small pool of helpers
(six on the tested Mac) for all the page's workers, and helpers choose a
collecting heap at random. A machine with a few idle processes (a shell at
its prompt, a database waiting for a client, PHP-FPM waiting for requests)
would soon pin all of them. Other workers' concurrent collections would
then depend on helpers that never return, which matches what was observed:

- an exiting process worker cannot finish destroying its VM
  (`~VM` → `Heap::lastChanceToFinalize`), so its `WebAssembly.Memory` and
  the reservation it charges (see [Memory per process](#memory-per-process))
  are never released;
- the kernel worker's own collection stalls. When retired reservations have
  filled the pool, creating the next process's memory runs a synchronous
  collection in the kernel worker, which never returns, and every process
  waiting for a syscall answer waits forever.

On the WordPress + MariaDB machine in Playwright's WebKit this hung the
machine within the first few terminal commands (4 of 4 runs stopped after
the first). Stack samples showed all six helpers in
`SlotVisitor::drainFromShared`, six collector threads in
`drainInParallelPassively`, four exiting workers in
`lastChanceToFinalize`, and the kernel in `Heap::waitForCollection`. With
JavaScriptCore's helper threads disabled (`JSC_numberOfGCMarkers=1`), the
same 20-command run passed twice. Web content cannot change that option.
With the workaround below, every run that booted completed all 20
commands (5 of 5; a sixth crashed during boot from the separate
[TextDecoder crash](#webkit-page-process-crash-while-creating-textdecoders)
before its mitigation), and the WebKit cases of
`apps/browser-demos/test/php-web-image-cli.spec.ts` passed 9 of 9.

**Workaround.** On JavaScriptCore each syscall wait is bounded at 100 ms.
After a timeout the waiter calls the host's heap safepoint, which allocates a
small `ArrayBuffer` and keeps waiting on the same request. The waiter is the
host's syscall submit module for current wasm32 and wasm64 programs (its
bounded exports import the safepoint), and the program's own glue for
programs linked before `kandelo.syscall-submit.v1` (the
`kernel.kernel_heap_safepoint` import, ABI 52). Under this hypothesis the allocation gives the VM an allocation
slow path at which it finishes the handed-off collection and releases its
helpers, so a blocked process is expected to hold a collection for at most
one interval instead of indefinitely. The kernel's answer, and the
syscall's blocking and errno semantics, are unchanged; the timeout is not
visible to the program. V8 and SpiderMonkey are not known to need
safepoints, so on Chromium, Firefox, and Node the host answers the first
timeout with an unbounded wait and the process waits exactly as before. The
host import lives in `host/src/heap-safepoint.ts`; the bounded waits are in
`crates/syscall-submit`. It keeps its newest allocation with `keepReachable`
(`host/src/keep-reachable.ts`), because a production bundle drops an
allocation that nothing reads.
A syscall the in-thread kernel runs in the process's own Worker (see
[the in-thread kernel](in-thread-kernel.md)) can also sleep: a pipe
read with no data, a futex wait, or a wait for the kernel lock. Those waits
are inside the kernel instance, and they are bounded the same way, through
the kernel import `host_heap_safepoint`.

A program that waits with its own `memory.atomic.wait32` gets no safepoint,
and the kernel cannot interrupt it either. A language runtime ported to
Kandelo must sleep through futex(2) or libc's locks. Go's runtime and Zig's
standard library were changed to do so
([Go](../sdk/go/patches/0032-runtime-Park-Kandelo-threads-in-the-kernel-futex.patch),
[Zig](../sdk/zig/0003-stdlib-musl.patch)); before that, idle Zig threads
stopped the whole machine during some `zig build` runs on WebKit.

The cost on JavaScriptCore is one wakeup per blocked thread per 100 ms. A
standalone reproduction (24 workers that start a collection and then block)
left all six helpers pinned and seven to eleven collections unfinished; with
safepoints it left none, and waking up without allocating did not help.
This entry stays suspected, for two reasons the measurements do not remove.
The standalone page's helper pinning is read from a manual stack sample, not
reported by the page itself, and a reproduction that needs a manual
observation does not judge itself. It becomes a confirmed WebKit defect only
when a standalone page reports the hang or the pinned helpers on its own,
without a person reading a sample, and the same page passes with the
workaround's allocation. Remove the workaround when JavaScriptCore releases
heap access while a thread is blocked in a synchronous atomic wait, or stops
handing a collection to such a thread.

### WebKit Atomics.waitAsync delivery to an idle worker

This is a confirmed WebKit defect with a tagged workaround in the host
runtime, recorded in the runtime workaround registry as
[`WEBKIT-WORKER-WAITASYNC-LOST-WAKE`](../tests/runtime-workarounds/WEBKIT-WORKER-WAITASYNC-LOST-WAKE/entry.md)
(evidence, standalone reproduction, draft report). A dedicated worker that
waits with `Atomics.waitAsync` can miss a wake that another thread sends
just as the worker returns to its event loop. `Atomics.notify` reports that
it woke the waiter, but the worker's promise settles only when an unrelated
timer or message next runs in that worker. Chromium and Firefox do not show
it. Native Safari has not been tested; the reproduction ran on Playwright's
WebKit 27.2.

The kernel Worker waits for every guest request this way, and a guest
blocks until the kernel answers, so the lost wake was a syscall that hung
until something else happened in the kernel Worker. With no other activity
it never returned. The syscall round-trip benchmark, a loop of `getpid` and
`pread` with nothing else running, hung in 8 of 32 WebKit runs.

WebKit fixed this on its main branch in December 2026
([bug 325822](https://bugs.webkit.org/show_bug.cgi?id=325822)); no public
Safari release branch had the fix on 2026-12-22.

**Workaround.** On WebKit browsers the kernel Worker runs a no-op timer while
a guest thread could send it a request
(`host/src/wait-async-delivery-bound.ts`). Each time it fires, the Worker's
event loop takes a turn and delivers a stranded wake. The loss still
happens, roughly once in a million syscalls in that benchmark, and then
costs up to about 10 ms instead of an unbounded wait. The delay is 10 ms
while guests make requests, and grows to at most 500 ms while they do not.
The timer stops when every guest thread waits for the kernel, as when a shell
sits at its prompt, because no request can arrive then. Other engines get no
timer.

The OPFS proxy worker (`host/src/vfs/opfs-worker.ts`) waits for its
requests the same way, with no bound of its own. The turns described in the
next section deliver a lost wake only for a while after a request. Whether it
meets the defect has not been tested.

### WebKit idle workers ignore messages for a second

This is a confirmed WebKit defect with a tagged workaround in the host
runtime, recorded in the runtime workaround registry as
[`WEBKIT-WORKER-OVERDUE-TIMER-STALL`](../tests/runtime-workarounds/WEBKIT-WORKER-OVERDUE-TIMER-STALL/entry.md)
(evidence, standalone reproduction, draft report). A dedicated worker that
has allocated memory and then been idle for more than about a second runs the
first message it gets, and does not look at the next one until a second
later. Chromium and Firefox do not show it. Native Safari has not been
tested; the reproduction ran on Playwright's WebKit 27.2.

With the in-thread kernel on, starting a process or a thread takes several
messages between Workers that sit idle between launches. On a machine that
had been idle, each `fork`, `exec`, `posix_spawn` and `pthread_create`
therefore took one second longer. With it off, a launch is usually one
message and rarely met the defect (1 of 24 measured).

**Workaround.** On WebKit browsers every long-lived Worker that waits in its
event loop takes a few extra turns of it after each activity, from no-op
timers (`host/src/worker-event-loop-turns.ts`). They let the engine's own
timers run before one is a second overdue, which is what starts the stall.
The first turn comes after 250 ms and each later delay doubles; after eleven
turns, about eight and a half minutes, an idle Worker has no such timer until
its next activity. Without the turns, the four operations took about 1,020 ms
on a machine idle for 1.5 to 15 s, and the first `fork` up to 3 s. With them,
and up to 45 s idle, they took 10 to 50 ms, the first `fork` up to 174 ms.
Other engines take no such turns. Whether WebKit delays these timers in a
hidden page, which could bring the pause back there, has not been measured.

### WebKit page-process crash while creating TextDecoders

This is a suspected WebKit problem with a tagged mitigation in the host
runtime, recorded in the runtime workaround registry as
[`WEBKIT-TEXTDECODER-WRAPPER-CRASH`](../tests/runtime-workarounds/WEBKIT-TEXTDECODER-WRAPPER-CRASH/entry.md). It is not a confirmed WebKit
bug: there is no standalone reduction, so the cause is a hypothesis that fits
the crash reports and the effect of the mitigation. The WebKit page process
could crash with `SIGSEGV` in
`HashMap<void*, Weak<JSObject>>::add`, called from
`cacheWrapper<TextDecoder>` while JavaScript constructed a `TextDecoder`.
The faulting addresses were data-like (for example `0x0403020100000008`),
so a table WebKit uses to track the worker's DOM wrappers appears to have
been corrupted. JavaScript cannot corrupt WebKit's native heap. In 24 of 25
crash reports the faulting thread was the newest worker, handling its first
message in interpreted code, which is a Kandelo process starting; in the
other it was the kernel worker.

The trigger was the burst of wrappers a process start created. The host
parsed each program's export and import names with a new `TextDecoder` per
name, in the kernel and again in the new process worker, and a PHP binary
exports about 22,000 names. In Playwright's WebKit, booting the
WordPress + MariaDB machine crashed in 5 of 32 runs, 8 of 32 without the
disposable memory-allocation workers, and 8 of 32 with JavaScriptCore's
concurrent collector off, so the crash is not the
[garbage-collection deadlock](#javascriptcore-garbage-collection-and-blocked-workers)
above. It also occurred before the PHP 8.5 upgrade. With one shared decoder
for those names, 32 of 32 boots succeeded. A standalone page that starts
nested workers which each construct 25,000 decoders did not crash, so the
reduction to a WebKit test case is incomplete. The entry becomes a confirmed
WebKit defect only when a standalone page reproduces the crash by itself and
judges its own outcome.

**Mitigation.** Wasm name parsing (`host/src/constants.ts`) and the
thread-patching export scans (`host/src/worker-main.ts`) share one
`TextDecoder`; `decode()` without `stream` keeps no state between calls.
Other host code still constructs decoders per call. A recurrence elsewhere
would be evidence for the hypothesis and a reason to build the standalone
reduction, not a reason to avoid `TextDecoder` as a rule.

### JavaScriptCore OMG drops OR operands on ARM64

This is a confirmed JavaScriptCore code-generation defect, recorded in the
runtime workaround registry as
[`JSC-OMG-CCMP-DROPS-OR-OPERANDS`](../tests/runtime-workarounds/JSC-OMG-CCMP-DROPS-OR-OPERANDS/entry.md)
with a standalone, self-judging reproduction. On ARM64, JavaScriptCore's
optimizing WebAssembly tier (OMG) compiles a branch on "this OR of plain
values and comparisons is zero" to a chain of conditional compares that
leaves some OR operands out, so the branch is taken when they are not
zero. It reproduces on Playwright WebKit 26.6 (JavaScriptCore 626.1.6+).
Playwright WebKit 27.2 (`webkit-2388`) and the released JavaScriptCore of
macOS 27.2.1 both returned the expected values in the standalone probe.
Chromium and Firefox are correct.

Kandelo meets it in the kgpu GL driver (`crates/kandelo-gl`): after about
36,000 calls, `glClear` treats a changed scissor box or color mask as
unchanged and sends no state update, so seven dEQP
`functional.color_clear` cases failed on WebKit only through slice 4b Task
6c ([kgpu conformance](graphics/kgpu-conformance.md)).
In the slice 4b Task 7 run (WebKit at `18bff107bb`) all 19 passed: that
build did not hit the defect, and why was not examined. The shape is ordinary
compiler output, so other guest WebAssembly can trigger it on the affected
engine. WebKit-only misbehavior that appears after a long run may share the
cause. The registry entry lists the platform-level
mitigations and their costs.

### Chromium texture respecification after a copy

The old WebGL bridge worked around this engine defect. The Rust GPU switch
deleted that code, so the workaround is retired; [`CHROMIUM-COPY-TEX-RESPEC`](../tests/runtime-workarounds/CHROMIUM-COPY-TEX-RESPEC/entry.md) keeps the
reproduction and its history.

### Chromium KMS presentation after a GPU restart

On Playwright Chromium 153.0.8010.12 on macOS, the worker's bitmap renderer
can accept a valid frame while continuing to display transparent pixels
after a GPU process restart. Kandelo uses a software 2D context in the
same display worker on that platform. Independently, a restored WebGL
canvas can produce transparent snapshots even when its framebuffer is
valid. After restoration, Kandelo reads the framebuffer into a reusable
device image and flips the WebGL row order during bitmap capture. The same
bounded handoff and display retirement apply to those bitmaps. See the
[worker display reproduction](../tests/runtime-workarounds/CHROMIUM-OFFSCREEN-BITMAP-RECOVERY/entry.md)
and the [WebGL snapshot reproduction](../tests/runtime-workarounds/CHROMIUM-WEBGL-SNAPSHOT-RECOVERY/entry.md).

### Chromium and WebKit WebGL finish() returns early

The old WebGL bridge worked around this engine defect. The Rust GPU switch
deleted that code, so the workaround is retired; [`CHROMIUM-WEBGL-FINISH-RETURNS-EARLY`](../tests/runtime-workarounds/CHROMIUM-WEBGL-FINISH-RETURNS-EARLY/entry.md) and [`WEBKIT-WEBGL-FINISH-RETURNS-EARLY`](../tests/runtime-workarounds/WEBKIT-WEBGL-FINISH-RETURNS-EARLY/entry.md) keep the
reproduction and its history. The kgpu GPU worker does not rely on `finish()`: a submission retires
when a WebGL fence placed after it signals
([architecture](architecture.md#retirement-on-gpu-completion)).

### Chromium before 160 keeps a terminated kernel Worker

Chrome stable 158.0.8127.108 and Playwright's Chromium 159.0.8154.6 can
leave a dedicated Worker alive after `terminate()` when that Worker ended
one of its own nested Workers shortly before, within about 300 ms in
measurements on macOS. The leaked Worker runs no more JavaScript and does
not answer DevTools, but its thread and memory stay until the page
closes. A standalone page with no Kandelo code reproduces it: an outer
module Worker starts short-lived nested module Workers, terminates them,
and is then terminated by the page. It leaked 8 to 17 of 40 outer Workers
on those builds, and none on Playwright's Chromium 160.0.8195.19, Chrome
Canary 161.0.8205.0, WebKit 27.2 or (beyond rare listing noise) Firefox.

Kandelo meets it when a computer is switched away: the kernel Worker's
destroy ends the machine's process Workers, and the page then terminates
the kernel Worker. Sway's bar starts `date` and `sleep` every second, so a
Sway computer usually has process Workers ending at that moment, and the
old kernel Worker sometimes survives the switch on affected Chrome
versions. Kandelo does not work around it: no web API reports when a
nested Worker's termination has finished, so a workaround could only wait
a guessed time. The Chromium 160 and 161 development builds above do not
reproduce it; a released Chrome 160 has not been checked yet. The test
suite runs on Playwright's Chromium 160.

### GLSL ES100 preprocessing and function-body scopes

The old WebGL bridge worked around this engine defect. The Rust GPU switch
deleted that code, so the workaround is retired; [`WEBGL-ESSL100-PARAMETER-SCOPE`](../tests/runtime-workarounds/WEBGL-ESSL100-PARAMETER-SCOPE/entry.md) keeps the
reproduction and its history. The Rust driver compiles GLSL ES 1.00 with its own front end
(`crates/kandelo-glsl`) and gives WebGL only its own GLSL ES 3.00 output.

### Firefox vertex-stage gl_DepthRange

The old WebGL bridge worked around this engine defect. The Rust GPU switch
deleted that code, so the workaround is retired; [`FIREFOX-VERTEX-DEPTH-RANGE-UNIFORM`](../tests/runtime-workarounds/FIREFOX-VERTEX-DEPTH-RANGE-UNIFORM/entry.md) keeps the
reproduction and its history.

### Firefox invariant gl_Position

On Playwright Firefox 155.0 and 159.0 on macOS (WebGL renderer "Apple M1,
or similar"), two vertex shaders that both declare `invariant gl_Position` and
compute it with the same expression can still give different window z when
one of them also writes another output from the same subexpressions (GLSL
ES 3.00.6 §4.6.1 requires identical values). A standalone, self-judging
reproduction is recorded as
[`FIREFOX-INVARIANT-POSITION-IGNORED`](../tests/runtime-workarounds/FIREFOX-INVARIANT-POSITION-IGNORED/entry.md);
Chromium and WebKit are correct. Guest OpenGL ES programs on the kgpu stack
meet it: dEQP-GLES2's and dEQP-GLES3's `functional.shaders.invariance`
each fail 12 cases on Firefox only
([kgpu conformance](graphics/kgpu-conformance.md)). Multi-pass rendering
that relies on invariance (a depth pre-pass then `GL_EQUAL`) can show
gaps. There is no workaround. A released Firefox, Linux, Windows and
other GPUs have not been checked.

### Firefox projected mipmap level of detail

On Playwright Firefox 159.0 on macOS (WebGL renderer "Apple M1, or
similar"), a quad drawn as two triangles under strong perspective samples
too detailed a mipmap level on the pixels along the triangles' shared
edge: the level of detail is up to 0.66 below the lower bound OpenGL ES
3.0.6 §3.8.10.1 places on it. 2D, 3D and cube textures are affected. A
standalone, self-judging reproduction is recorded as
[`FIREFOX-PROJECTED-MIPMAP-EDGE-LOD`](../tests/runtime-workarounds/FIREFOX-PROJECTED-MIPMAP-EDGE-LOD/entry.md);
Chromium and WebKit are correct. Guest OpenGL ES programs on the kgpu
stack meet it: `texture.mipmap.*.projected` fails 19 dEQP-GLES3 and 9
dEQP-GLES2 cases on Firefox only
([kgpu conformance](graphics/kgpu-conformance.md)). Perspective-projected
mipmapped surfaces can show aliased texels along each quad's diagonal.
There is no workaround. A released Firefox, Linux, Windows and other GPUs
have not been checked.

### Firefox SAMPLE_COVERAGE_INVERT

On Playwright Firefox 159.0 on macOS (WebGL renderer "Apple M1, or
similar"), `sampleCoverage(value, true)` covers the same samples as
`sampleCoverage(value, false)` for every value above 0, where OpenGL ES
3.0.6 §4.1.3 requires the complement. A standalone, self-judging
reproduction is recorded as
[`FIREFOX-SAMPLE-COVERAGE-INVERT-IGNORED`](../tests/runtime-workarounds/FIREFOX-SAMPLE-COVERAGE-INVERT-IGNORED/entry.md);
Chromium and WebKit are correct. Guest OpenGL ES programs on the kgpu
stack meet it: four dEQP-GLES3 `multisample.fbo_{4,max}_samples`
coverage-invert cases fail on Firefox only
([kgpu conformance](graphics/kgpu-conformance.md)). Rendering that splits
a pixel's samples between two draws with inverted coverage draws the same
samples twice. There is no workaround. A released Firefox, Linux, Windows
and other GPUs have not been checked.

### Firefox cube-map textureGrad

On Playwright Firefox 159.0 on macOS (WebGL renderer "Apple M1, or
similar"), `textureGrad` on a cube sampler ignores one of the two
tangential gradient components on each face (y on ±X, z on ±Y, x on ±Z),
so a gradient along only that axis samples the base level (GLSL ES
3.00.6 §8.8 and OpenGL ES 3.0.6 §3.8.10 fix the level). A standalone,
self-judging reproduction is recorded as
[`FIREFOX-CUBE-GRAD-COMPONENT-DROPPED`](../tests/runtime-workarounds/FIREFOX-CUBE-GRAD-COMPONENT-DROPPED/entry.md);
WebKit is correct on every face and Chromium on the faces dEQP tests.
Guest OpenGL ES programs on the kgpu stack meet it: four dEQP-GLES3
`shaders.texture_functions.texturegrad` cube cases fail on Firefox only
([kgpu conformance](graphics/kgpu-conformance.md)). There is no
workaround. A released Firefox, Linux, Windows and other GPUs have not
been checked.

### Firefox minifying NEAREST blits

On Playwright Firefox 159.0 on macOS (WebGL renderer "Apple M1, or
similar"), a minifying `blitFramebuffer` with `NEAREST` can copy the
wrong source column into part of a destination column (from the
destination rectangle's diagonal to its edge), so a blitted grid of
uniform cells is no longer a grid (OpenGL ES 3.0.6 §4.3.3 scales x and y
independently). A standalone, self-judging reproduction is recorded as
[`FIREFOX-BLIT-NEAREST-MIN-INCONSISTENT`](../tests/runtime-workarounds/FIREFOX-BLIT-NEAREST-MIN-INCONSISTENT/entry.md);
Chromium and WebKit are correct. Guest OpenGL ES programs on the kgpu
stack meet it: three dEQP-GLES3 `fbo.blit.rect.nearest_consistency_min*`
cases fail on Firefox only. Firefox also fails 11 other `fbo.blit` cases
that no standalone page reproduces yet; they remain suspected
([kgpu conformance](graphics/kgpu-conformance.md)). There is no
workaround. A released Firefox, Linux, Windows and other GPUs have not
been checked.

### Chromium and WebKit sRGB uploads from a pixel unpack buffer

On Playwright Chromium 159 and WebKit 27.2 on macOS, a WebGL 2
`texSubImage2D` or `texSubImage3D` that reads its texels from a buffer
bound to `PIXEL_UNPACK_BUFFER` into an `SRGB8_ALPHA8` image leaves an
image that samples without sRGB decoding (OpenGL ES 3.0.6 §3.8.16
requires the decode); the same upload from memory decodes. Firefox 159
is correct. A standalone, self-judging reproduction is recorded as
[`WEBGL-SRGB-UNPACK-BUFFER-UNDECODED`](../tests/runtime-workarounds/WEBGL-SRGB-UNPACK-BUFFER-UNDECODED/entry.md).
The GL driver works around it on every engine: an upload into a
`GL_SRGB8` or `GL_SRGB8_ALPHA8` image from a pixel unpack buffer is
copied from the driver's own copy of the store and uploaded as from
client memory, after one read-back of the store when the driver holds
no copy. Uploads into other formats still read the store in place on
the GPU.

### Firefox WebGL query and compiler defects seen by guest OpenGL ES

The old WebGL bridge worked around this engine defect. The Rust GPU switch
deleted that code, so the workaround is retired; [`FIREFOX-ESSL100-STRUCT-HIDING`](../tests/runtime-workarounds/FIREFOX-ESSL100-STRUCT-HIDING/entry.md) and [`FIREFOX-RENDERBUFFER-EMPTY-SIZE`](../tests/runtime-workarounds/FIREFOX-RENDERBUFFER-EMPTY-SIZE/entry.md) and [`FIREFOX-VALIDATE-UNLINKED-PROGRAM`](../tests/runtime-workarounds/FIREFOX-VALIDATE-UNLINKED-PROGRAM/entry.md) keep the
reproduction and its history. The Rust driver answers GL queries from its own state, so these
engine answers no longer reach a guest.

### WebKit page-process crash when thread workers end

This is a confirmed WebKit defect, recorded in the runtime workaround
registry as
[`JSC-SHARED-MEMORY-GROW-INSTANCE-TEARDOWN`](../tests/runtime-workarounds/JSC-SHARED-MEMORY-GROW-INSTANCE-TEARDOWN/entry.md).
JavaScriptCore crashes the web content process (`SIGSEGV` in
`JSWebAssemblyInstance::updateMatchingCachedMemoriesConcurrently`) when one
thread grows a shared `WebAssembly.Memory` by at least one page while
another thread destroys an instance that imports it, whether its worker is
terminated or closed or the garbage collector frees it. Standalone pages
with no Kandelo code crash Playwright's WebKit every time; Chromium and
Firefox run them clean.

Every Kandelo pthread binds one instance to its process memory in its own
worker, and the rest of the process keeps growing that memory, so an
exiting thread used to crash the tab. On WebKit only (detected from the
user agent), process and thread workers keep every instance bound to
process or kernel memory until their program ends, then have those
instances collected, keeping the memories alive, before the worker may be
ended. The collection usually takes a few milliseconds, and the process's
exit does not wait for it. Workers are never reused. Chromium, Firefox and
Node.js terminate thread workers as soon as the thread exits.

### WebKit threads that start with an old memory size

This is a confirmed WebKit defect in Safari 27.3.1, fixed upstream but not in
a released Safari, recorded in the runtime workaround registry as
[`JSC-SHARED-MEMORY-GROW-STALE-INSTANCE-SIZE`](../tests/runtime-workarounds/JSC-SHARED-MEMORY-GROW-STALE-INSTANCE-SIZE/entry.md).
When one thread grows a shared `WebAssembly.Memory` while another creates an
instance on it, the new instance can keep the old size. Its loads and stores
work, but `memory.size` is too small and optimized `memory.copy` and
`memory.fill` trap on valid addresses. A program that started a thread while
another thread mapped memory could therefore die with SIGSEGV.

On WebKit only, the host compares the memory's size before and after it
creates an instance for a pthread, a side module or a forked child, and
creates the instance again if the memory grew meanwhile. A side module's
start function runs once, in the instance that is kept. Programs need no
rebuild. The Node host does the same under Bun, whose engine has the defect
too.

### WebKit code that keeps an old memory size across an atomic load

This is a confirmed WebKit defect in Safari 27.3.1 and Bun 1.5.0, not fixed
upstream, recorded in the runtime workaround registry as
[`JSC-OMG-REUSES-MEMORY-SIZE-ACROSS-ATOMICS`](../tests/runtime-workarounds/JSC-OMG-REUSES-MEMORY-SIZE-ACROSS-ATOMICS/entry.md).
A function that reads the memory size itself
(`__builtin_wasm_memory_size`) and then spins on an atomic until another
thread has mapped memory can trap when it fills or copies into that memory,
or read the old size again. The program then dies with SIGSEGV. Loads and
stores work, and an old size never lets an invalid access through. Programs
that use `malloc` and `mmap` and never read the memory size are not affected,
and no package built for Kandelo is known to be. There is no workaround in
Kandelo. A program can read the size with `__builtin_wasm_memory_grow(0, 0)`
or wait on a condition variable instead of spinning.

### WebKit grid item shrinking after an absolutely positioned child

This is a confirmed WebKit defect, recorded in the runtime workaround
registry as
[`WEBKIT-GRID-ITEM-ABSPOS-INSERT-SHRINK`](../tests/runtime-workarounds/WEBKIT-GRID-ITEM-ABSPOS-INSERT-SHRINK/entry.md).
In a grid with a definite height and an explicit column template, a grid
item that is a flex container fills its stretched row until an absolutely
positioned child is added to it. Playwright's WebKit 27.2 then lays the
item out at its content height, still inside the full-height row, and
keeps that size until something else changes its layout. A standalone page
with no Kandelo code reproduces it; Chromium and Firefox keep the item at
the row's height.

The computer view met it when a KMS display booted. The KMS pane is
measured while hidden, in an absolutely positioned slot inside the primary
surface, so it can report its size to the kernel before the machine's
command picks a video mode. On WebKit the surface shrank as that slot was
added, and the kernel was first told a display about three quarters of the
real height. The computer view's workspace is now a flex column rather
than a one-cell grid, so no browser lays it out through the defect.

### Firefox slow WebAssembly exceptions in large programs

In Firefox, throwing a WebAssembly exception takes longer the more
exception handlers the program contains, even handlers that never run. For
every frame an exception passes, Firefox searches the module's handlers
one by one. A standalone, self-judging reproduction is recorded as
[`FIREFOX-WASM-HANDLER-LINEAR-SEARCH`](../tests/runtime-workarounds/FIREFOX-WASM-HANDLER-LINEAR-SEARCH/entry.md):
a throw through 11 frames on released Firefox 161.0.1 on macOS takes 22 to
35 µs with no other handlers in the module and 414 to 479 µs with 100,000.
Chromium and WebKit stay under 1 µs. Programs that throw often, such as
Ruby code that creates many fibers, start slowly and speed up as Firefox
recompiles the functions they use. Results are correct. There is no
workaround. Mozilla tracks the cause as
[bug 1966536](https://bugzilla.mozilla.org/show_bug.cgi?id=1966536). Linux
and Windows have not been checked.

### Firefox crash when a Worker ends a starting classic Worker

Playwright's Firefox 155 crashes its content process when a dedicated
Worker terminates a nested classic Worker that is still starting. Module
Workers do not crash, and Kandelo creates only module Workers on Firefox (its
kernel Worker and every process and thread Worker), so Kandelo is not
affected and has no workaround for it. Nested Workers must stay module
Workers. The standalone reproduction and measurements are in
[`docs/measurements/2026-10-28-firefox-nested-classic-worker-termination.md`](measurements/2026-10-28-firefox-nested-classic-worker-termination.md).

### Compiler engine limits

The base shell lazily loads its C/C++ SDK on first use. Compiler acceptance
passes the full sequential C/C++ cases on Node and Chromium, and its C
cases and a small C++ program on the bundled WebKit engine. Firefox passes
the libc++ containers/entropy case using `<random>` in a fresh shell, but
repeated LLVM launches can exhaust its [executable-code arena](#firefox-executable-code-limit).
The engine warns `failed to allocate executable memory for module`, and
the shell reports an I/O error before Clang starts. The compiler browser
test checks that exact boundary and tests fresh-session C++ separately;
large-module sharing/reclamation remains follow-up work.

WebKit runs have also reached a native Wasm call-stack limit during this
case. The worker reports `Maximum call stack size exceeded` inside
`clang::Sema`; the `clang -cc1` compile job dies with SIGSEGV and the driver
exits 1. The compiled program's linker stack size applies to the program's
linear-memory C stack. The compiler browser test verifies actual program
output when compilation succeeds and records the specific stack diagnostic
and exit status when this limit occurs. See [in-guest compilation](sdk-guide.md#compile-inside-the-base-shell).

The browser host never runs SDK tools natively. A Node host can run a
guest's compiler, linker and archiver as the build machine's SDK tool
([Running SDK tools natively](sdk-guide.md#running-sdk-tools-natively)),
because it has host directories to mount and a native SDK to run. In the
browser the SDK driver's request is refused at once and every compile runs
in the guest.

### Engine stack depth

Guest Wasm calls run on the browser engine's native stack, separately from
the C stack the program keeps in Wasm linear memory. A deep enough recursion
exhausts it: the worker reports the engine's stack overflow and the process
dies with SIGSEGV (status 139). Large compilers hit this first, for example
Clang's template instantiation (see [Compiler engine limits](#compiler-engine-limits))
and the guest D compiler's semantic passes when `dub` builds a package. The
linker's stack size and Kandelo's memory profiles do not change it.

Playwright WebKit gives far less depth than Chromium, and how much depends
on which tier runs the code. Depth reached by small recursive functions, one
deep call per fresh worker and module (Playwright WebKit 26.6 and Chromium
153 on macOS, 2026-11-24):

| Function | WebKit first call | WebKit second call | WebKit after warm-up | Chromium first call | Chromium after warm-up |
|---|---|---|---|---|---|
| no locals | 906–2,510 | 556 | 41,669 | 7,933 | 53,049 |
| 64 used `i64` locals | ~290 | 229 | 6,250 | 880 | 935 |
| 64 unused `i64` locals | ~310 | 229 | 41,669 | 880 | 53,049 |
| 64 parameters | 149 | 124 | 2,654 | 367 | 4,529 |

Read from these numbers, not from WebKit's source: a function's first deep
call runs in WebKit's interpreter, that call moves it to the baseline
compiler, whose frames are the largest, and warmed-up code reaches the
optimizing tier. In the baseline tier each frame costs a fixed amount of
about 45 locals, plus one per declared local whether used or not, one per
operand-stack value, and about 2.4 per parameter. Code size made no
difference, and module and classic workers measured the same. On WebKit, a
deep call after an overflow in the same worker also reaches less depth, so
probes that search for the limit in one worker understate it.

Kandelo keeps its own share of each frame small. Fork instrumentation adds
locals only to functions that a fork can return or unwind through
([fork-instrumentation.md](fork-instrumentation.md#engine-stack-depth)).
An earlier guest D compiler, instrumented for fork through nearly all of its
code, overflowed on its first WebKit compile in the in-guest DUB build; the
same compile passed on Chromium and Node. The shipped guest compiler has no
fork path and no fiber support, is compiled with Wasm tail calls, and is
optimized without inlining. Its first in-guest DUB build passed three of
three cold WebKit runs
([sdk/d/README.md](../sdk/d/README.md#dub-and-ldc-inside-a-guest)). A first
run of deeper recursion in a large program can still overflow on WebKit;
that is the current boundary.

A program can go deeper by continuing on another thread, because each thread is
a Worker with an engine stack of its own. The guest Zig compiler does this.
`zig build` compiles a build runner whose 75-branch `else if` chain nests
about 150 bodies in each compiler pass, and it used to exit with status 139 on
WebKit. The overflow came at 121 nested bodies in semantic analysis (about
2.8 KB per frame in the baseline tier) and, with that frame made smaller, at
81 in a later pass whose optimizing-tier frames were about 6 KB. Those passes
now continue on a helper thread after 48 and 24 nested bodies
([the patch](../sdk/zig/guest/0003-continue-nested-code-on-other-threads.patch)).
Two limits remain on Playwright WebKit 27.2 (2026-12-24):

- Zig's parser and AstGen still use one stack. A 150-branch `else if` chain
  compiled; a 300-branch chain exited with status 139. Chromium compiled 600.
- The SDK's Clang, which lowers Zig's output, fits only with WebKit's
  optimizing tier. With that tier turned off through a JavaScriptCore debug
  option, Zig finished compiling the build runner and Clang then overflowed.

Whether any of this is a WebKit defect rather than a design choice is not
established. The WebAssembly specification sets no minimum depth, and no
entry exists in `tests/runtime-workarounds/`. A way to remove the limit on
every engine, by moving older activations into linear memory with the fork
continuation machinery, is described as possible future work in
[fork-instrumentation.md](fork-instrumentation.md#possible-future-work-spilling-activations-off-the-engine-stack).

### Text-mode web browsing (ELinks) in the browser

The shell image ships ELinks, a text-mode web browser, built with the
QuickJS-NG JavaScript engine. `elinks <url>` browses interactively and
`elinks -dump <url>` prints a page as text. The image's
`/etc/elinks/elinks.conf` turns page JavaScript on (upstream ships it off) and
selects 24-bit color; both are ordinary ELinks options a user can change.

On the Node.js host ELinks uses real TCP sockets. In the browser its requests
cross the same boundary as every other guest HTTP client (the CORS proxy
profile is described under [Kandelo session UI](#kandelo-session-ui)): the
kernel terminates the guest's TLS locally and re-issues the request with
`fetch()` through the CORS proxy. Plain page loads work that way — fetching
`example.com`, Hacker News, a Wikipedia article, DuckDuckGo's HTML search
results, and CNN's lite site were each checked in Chromium. The boundary does
change what a browser-hosted ELinks can do:

- **No cookies, so no logins.** The Fetch API never exposes `Set-Cookie`
  response headers to script, so they cannot be relayed to the guest and
  ELinks never learns a site's cookies. Sites that need a session (logins,
  carts, consent walls that set a cookie) do not work. This is a browser
  limit, not an ELinks setting: ELinks's own cookie support is compiled in and
  works on Node.js. A request that does carry a `Cookie` header is refused
  before dispatch rather than sent without it, as described above.
- **Sites see the real browser's `User-Agent`.** `User-Agent`,
  `Accept-Language`, and `Referer` are set by the browser on every `fetch()`;
  ELinks's values never reach the site. A site that serves simplified HTML to
  text browsers by sniffing the user agent will serve its full page instead.
- **HTTP and HTTPS only.** ELinks is built with Gopher, Gemini, finger, and
  FTP support, but those need raw TCP, which a browser cannot open. They have
  not been tested on Node.js either.
- **Form submission is untested.** A `POST` crosses the proxy only with the
  request headers the proxy profile allows; ELinks's form posts have not been
  checked against it.

The ELinks build itself leaves out features whose libraries Kandelo does not
package: translations (the interface is English), regular-expression search,
international domain names, XBEL bookmark import/export, and brotli or zstd
content decoding. `elinks -version` lists what is compiled in.

### SDL rendering needs the kgpu GPU, which serves only the group that has it

SDL2 on Kandelo presents video through its KMSDRM backend with the OpenGL ES 2
renderer. The SDL2 playground, LÖVE and `ffplay` link the Rust driver
through the SDK's `-lEGL -lGLESv2` (Rust GPU slices 6 and 7), whose GPU
serves only programs in the memory group that has it: the browser
computers start them in that group, and a Node host needs a WebGL 2
factory (`kgpuWebGL2Factory`). Anywhere else, an ordinary process and a
member of another group included,
`eglInitialize` fails with the driver's one-line diagnostic
(`kandelo-gl: eglInitialize: the GPU serves only programs in the memory group that has it ...
(EOPNOTSUPP)`). SDL2's KMSDRM backend implements no window framebuffer, so
SDL's software renderer cannot present there either. A program that creates
an SDL renderer therefore shows video only when it runs in that group. Elsewhere
`ffplay` also reports `Failed to create window: ...` and exits as upstream
does (status 0). LÖVE reports the SDL window failure and exits with status
1 before executing the game's `main.lua`.
`ffplay -nodisp` still plays audio through SDL's OSS backend to `/dev/dsp`,
and FFmpeg's own `fbdev` and `oss` outputs work on both hosts. The SDL playground
also exits 1 at window creation before starting its editor. Its native editor
logic is tested separately; visual and shader behavior require a grouped
launch.

Why not a Node software path: it would need either a GL implementation on the
Node host or a KMSDRM window framebuffer in SDL, and SDL's KMSDRM backend has no
framebuffer path upstream. Residual risk: an SDL program that falls back from a
failed renderer differently from ffplay may behave differently on Node than in
the browser.

### npm registry access in the browser

The Node demo uses npm's canonical `https://registry.npmjs.org/` registry.
Registry metadata and tarballs traverse the ordinary browser TLS and configured
proxy boundary. Kandelo does not rewrite registry URLs, package metadata, or
tarball locations and has no npm- or package-specific proxy routing.

### Firefox worker-canvas extraction investigation

A standalone pixel-judging [reproduction](../tests/runtime-workarounds/FIREFOX-OFFSCREEN-EXTRACTION/entry.md)
tracks transparent `drawImage`/`getImageData` results from an opaque
worker-painted canvas during native readback. No product workaround is
implemented. The separate Cage whole-frame screenshot failure and Firefox
cursor rendering failure remain open; this extraction evidence does not
establish their cause or waive their acceptance assertions.

### Firefox sampler-array linking

The old WebGL bridge worked around this engine defect. The Rust GPU switch
deleted that code, so the workaround is retired; [`FIREFOX-SAMPLER-ARRAY-DISPATCH-LINK-CRASH`](../tests/runtime-workarounds/FIREFOX-SAMPLER-ARRAY-DISPATCH-LINK-CRASH/entry.md) keeps the
reproduction and its history.

### Shared desktop display transport

Cage, Sway and Sway/SFWBar run through the normal shell profiles and Activities.
Use `./run.sh browser` for the canonical image, or `./run.sh browser --partial`
with the [desktop package selection](shared-memory-groups.md#shell-desktops-and-partial-development-images).
No additional preview build flag or derived desktop image is needed.

Grouped byte launches on Node and browser publish completion only after exact
execution-image retirement and the existing Rust-owned root reap. Rust checks
that an exited record belongs to the host parent (`ppid=0`); a guest parent's
child remains available to its normal wait calls. Destroy also awaits a root
reap deferred by a busy kernel entry, even after its execution image leaves the
live map. The live process list omits zombies; use the actual `/proc/PID/stat`
record when verifying root reclamation.

The desktops present through the kgpu display: the GPU worker's presenter
draws the KMS display and the kernel worker relays each frame to the page's
display sink ([kgpu display](#kgpu-display)). Guest memories, their backing
buffers and views never reach the page. The Rust GPU switch deleted the
earlier grouped bitmap relay (`kmsAttachBitmapRelay`) and its display worker;
[`FIREFOX-BITMAP-PORT-STARTUP`](../tests/runtime-workarounds/FIREFOX-BITMAP-PORT-STARTUP/entry.md)
keeps the history of its startup workaround.

The shell's group has a 1 GiB backing ceiling (512 MiB on iPhone and iPad),
shared by every program on the KMS display, without an additional small
process/task quota. Embedders can supply explicit count quotas; kernel
metadata, backing allocation and host workers remain finite resources.
