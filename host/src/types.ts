import type { RealtimeClockBinding } from "./vfs/time";

export interface KernelConfig {
  /**
   * The kgpu GPU worker this kernel worker may start (`kgpu/kgpu-host.ts`).
   * Absent, or with renderer "null", the kernel has no renderer and guest
   * context creation answers ENODEV.
   */
  kgpu?: import("./kgpu/kgpu-host").KgpuHostConfig;
  /**
   * Starts the kernel's fork resume generator Worker (`fork-resume-service.ts`),
   * which the kernel worker starts when a Worker first connects to it.
   * Absent, every on-demand fork resume that needs the generator fails.
   */
  forkResumeServiceWorker?: () => import("./fork-resume-service").ForkResumeServiceWorker;
  /**
   * [RUNTIME-WORKAROUND: JSC-TERMINATE-WASM-LOOP]
   * Starts the kernel's retirement checks rewriter Worker
   * (`retirement-checks-service.ts`). Set only on an engine whose
   * `Worker.terminate()` does not stop a Wasm loop, which is
   * JavaScriptCore; absent, programs run as they were built. No Node.js
   * host sets it: V8 stops the loop.
   */
  retirementChecksWorker?: () => import("./retirement-checks-service").RetirementChecksWorker;
  maxWorkers: number;
  dataBufferSize: number;
  useSharedMemory: boolean;
  /** The most memory a process may have, in pages. */
  maxProcessPages?: number;
  /** Host default pthread slots when process wasm declares -1. */
  defaultThreadSlots?: number;
  /** Log every syscall with decoded args and return values to stderr */
  enableSyscallLog?: boolean;
  /**
   * Let process and pthread Workers run eligible syscalls in their own
   * kernel instance (docs/in-thread-kernel.md). Default true; false sends
   * every syscall through the kernel Worker's channel.
   */
  directSyscalls?: boolean;
  /** Permit native TCP listener publication when the host supplies that capability. */
  publishTcpListeners?: boolean;
  /** Log syscalls only for processes with this ptrWidth (4 or 8). Useful when
   *  one wasm64 process in a multi-process demo is misbehaving and the rest
   *  are wasm32 — enabling enableSyscallLog drowns the trace in unrelated
   *  syscalls. */
  syscallLogPtrWidth?: 4 | 8;
  /**
   * Ceiling for the kernel's own wasm address space, in 64 KiB pages.
   *
   * Defaults to {@link DEFAULT_KERNEL_MAX_PAGES}. Hosts whose engine charges a
   * declared `maximum` against a reservation pool supply a smaller budget —
   * see `runtime-memory-profile.ts`.
   */
  kernelMaxPages?: number;
  rootfsMetadataBytes?: number;
  maxVfsFileReadBytes?: number;
  /**
   * Deterministic image-build mode, for kernels an image builder boots while
   * building a VFS image: `CLOCK_REALTIME` counts up from `epochSeconds` and
   * all entropy comes from a stream seeded by `seed`, so the software the
   * build runs writes the same bytes every time. Seeded entropy is public;
   * never set this for a machine a person uses. Only the Node host's image
   * builders set it (`NodeKernelHost`'s `imageBuildDeterminism`); the browser
   * host has no way to. See `crates/runtime-core/src/image_build_determinism.rs`.
   */
  imageBuildDeterminism?: ImageBuildDeterminism;
  /**
   * Processors the machine reports to its programs through `sysconf` and
   * `sched_getaffinity`, so `nproc` and `make -j$(nproc)` see them: the
   * processors the host can run guest workers on. The kernel clamps it to
   * 1..32. Absent, or with a kernel that predates `kernel_set_cpu_count`,
   * the machine has one processor.
   */
  cpuCount?: number;
  /**
   * The host machine's memory and load as of now, which `sysinfo` returns
   * and musl's `sysconf(_SC_PHYS_PAGES)` reads. Called at boot and before
   * each `sysinfo`. Absent, `sysinfo` fails with ENOSYS rather than report
   * figures nobody measured; image builders leave it absent, since what
   * they report must not depend on the building machine.
   */
  machineUsage?: () => MachineUsage | undefined;
}

/** The host machine's memory and load. See {@link KernelConfig.machineUsage}. */
export interface MachineUsage {
  /** Bytes of memory the host has. */
  totalRam: number;
  /** Bytes of that memory not in use. */
  freeRam: number;
  /** Load averages over 1, 5 and 15 minutes, as `os.loadavg()` gives them. */
  loads: readonly [number, number, number];
}

/** See {@link KernelConfig.imageBuildDeterminism}. */
export interface ImageBuildDeterminism {
  /**
   * A number naming the build step (a non-negative safe integer). Different
   * steps use different seeds so their streams are unrelated.
   */
  seed: number;
  /** The instant the image's clock starts at: the image's SOURCE_DATE_EPOCH. */
  epochSeconds: number;
}

export interface StatResult {
  /** Exact filesystem identity values. Native backends should prefer bigint. */
  dev: number | bigint;
  ino: number | bigint;
  mode: number;
  nlink: number;
  uid: number;
  gid: number;
  size: number;
  rdev?: number | bigint;
  blksize?: number;
  /** Exact allocation in 512-byte units. Absent when the backend cannot observe it. */
  blocks?: number | bigint;
  atimeMs: number;
  mtimeMs: number;
  ctimeMs: number;
}

export interface StatfsResult {
  type: number;
  bsize: number;
  blocks: number;
  bfree: number;
  bavail: number;
  files: number;
  ffree: number;
  fsid: number;
  namelen: number;
  frsize: number;
  flags: number;
}

/** `null` represents a successful indeterminate/unsupported-option result. */
export type PathconfValue = number | null;

/**
 * An exact signed i64 file offset. Ordinary offsets remain numbers; bigint is
 * used when a Wasm64 caller's value cannot be represented safely as a number.
 */
export type HostFileOffset = number | bigint;

/**
 * The result of one append operation while the backing still owns its EOF
 * serialization boundary.
 *
 * `end` is the file position immediately after the bytes reported by
 * `written`. Keeping both values prevents callers from reconstructing the
 * append start from a stale pre-write stat.
 */
export interface AppendOutcome {
  readonly written: number;
  readonly end: HostFileOffset;
}

/** What [`PlatformIO.lstatComponents`] found. */
export interface ComponentWalk {
  stats: StatResult[];
  /** The error looking up the name after the last of `stats` failed with. */
  stopped?: unknown;
  anchor: number;
}

export interface PlatformIO {
  /**
   * Resolve and materialize deferred backing for a path before a synchronous
   * open/read consumer enters the filesystem. Implementations without lazy
   * backing may omit this hook.
   */
  preparePath?(path: string): Promise<boolean>;
  open(path: string, flags: number, mode: number): number;
  close(handle: number): number;
  read(
    handle: number,
    buffer: Uint8Array,
    offset: HostFileOffset | null,
    length: number,
  ): number;
  write(
    handle: number,
    buffer: Uint8Array,
    offset: HostFileOffset | null,
    length: number,
  ): number;
  /**
   * Atomically resolve EOF, apply an optional exclusive file-size ceiling,
   * and append within one backing-owned operation.
   */
  append(
    handle: number,
    buffer: Uint8Array,
    length: number,
    limit: HostFileOffset | null,
  ): AppendOutcome;
  seek(
    handle: number,
    offset: HostFileOffset,
    whence: number,
  ): HostFileOffset;
  fstat(handle: number): StatResult;
  /** Filesystem identity and set-ID policy bound to this exact open handle. */
  fstatfs?(handle: number): StatfsResult;
  fpathconf(handle: number, name: number): PathconfValue;

  /**
   * Qualify a filesystem-reported inode within this PlatformIO instance.
   *
   * The path is used only to select the owning mount/backend; callers may
   * pass the remembered path of an unlinked or renamed open file. Equal
   * identities must name the same underlying file object, including through
   * hard links. Return null when the backend cannot promise stable object
   * identity (for example, a backend that reports no inode number).
   */
  fileIdentity?(path: string, dev: bigint, ino: bigint): string | null;

  /**
   * Qualify an inode through an already-open file handle.
   *
   * Unlike `fileIdentity`, this must not resolve the remembered pathname: an
   * open file remains a valid mmap backing after that name is unlinked or
   * renamed. Return null when the backend cannot promise stable identity.
   */
  fileHandleIdentity?(handle: number, dev: bigint, ino: bigint): string | null;

  /**
   * Metadata for a guest path, for this host's OWN bookkeeping only.
   *
   * This is NOT part of the kernel contract and backs no `env.host_*` import.
   * The kernel never asks this host to resolve a path; its sole caller is the
   * shared-mmap backing lookup in `kernel-worker.ts`, which needs a file's
   * identity to find the mapping it already created for that file.
   *
   * It is the last path-shaped method on this interface, and it survives only
   * because the mmap-coherence machinery that needs it is keyed by path rather
   * than by descriptor. Reworking that is a change to the worker's mapping
   * model, not to the host filesystem contract.
   */
  stat(path: string): StatResult;

  // Directory-relative operations.
  //
  // The kernel owns the POSIX namespace. It resolves mount routing, `..`, and
  // symlink chains itself, then asks this host to resolve exactly ONE path
  // component relative to a directory handle this host previously issued. No
  // method here ever receives a guest path, a mount prefix, a `..`, or a
  // symlink chain, and `name` is always a single component (`"."` naming the
  // directory itself).
  //
  // This whole group is an OPTIONAL capability: "expose a real host
  // directory". A host with no host-backed mount implements none of it, and
  // the kernel never calls it, because no path can reach a mount that does not
  // exist.

  /**
   * Directory handles naming each mount's root, published to the kernel at
   * boot as the anchors for its per-component walks.
   */
  foreignMountRoots(): { prefix: string; handle: number }[];

  /**
   * Open one component relative to a directory handle. `O_DIRECTORY` yields
   * another directory handle; anything else yields a file handle. Both share
   * one id space and are released by `close`.
   */
  openat(dirHandle: number, name: string, flags: number, mode: number): number;
  /** `AT_SYMLINK_NOFOLLOW` describes a symlink rather than its target. */
  fstatat(dirHandle: number, name: string, flags: number): StatResult;
  /**
   * Optional: `fstatat(..., AT_SYMLINK_NOFOLLOW)` of each plain name in
   * turn, each in the directory the name before it named, for a run of
   * names the kernel's path walk is about to look up one by one. Stops after
   * a non-directory or at the first failure (`stopped`), so it follows no
   * symlink and reaches exactly what the per-name calls would. `anchor` is a
   * new directory handle for the directory holding the last name looked up,
   * or -1 when that is `dirHandle`.
   */
  lstatComponents?(dirHandle: number, names: readonly string[]): ComponentWalk;
  mkdirat(dirHandle: number, name: string, mode: number): void;
  /** `AT_REMOVEDIR` selects `rmdir(2)` semantics. */
  unlinkat(dirHandle: number, name: string, flags: number): void;
  renameat(
    oldDirHandle: number,
    oldName: string,
    newDirHandle: number,
    newName: string,
  ): void;
  linkat(
    oldDirHandle: number,
    oldName: string,
    newDirHandle: number,
    newName: string,
  ): void;
  /** `target` is opaque data stored verbatim; only `name` names an entry. */
  symlinkat(target: string, dirHandle: number, name: string): void;
  readlinkat(dirHandle: number, name: string): string;
  fchmodat(dirHandle: number, name: string, mode: number): void;
  /** `AT_SYMLINK_NOFOLLOW` selects `lchown(2)`. */
  fchownat(
    dirHandle: number,
    name: string,
    uid: number,
    gid: number,
    flags: number,
  ): void;
  utimensatAt(
    dirHandle: number,
    name: string,
    atimeSec: number,
    atimeNsec: number,
    mtimeSec: number,
    mtimeNsec: number,
    flags?: number,
  ): void;
  /**
   * Return and consume the next entry of a directory handle. If this throws,
   * the iterator must stay on that entry so the caller can retry without a
   * directory-position gap: the kernel may return a short successful
   * `getdents64` after copying earlier records and retry on the next syscall.
   */
  readdir(
    handle: number,
  ): { name: string; type: number; ino: number | bigint } | null;

  // File operations
  ftruncate(handle: number, length: number): void;
  fsync(handle: number): void;
  fchmod(handle: number, mode: number): void;
  fchown(handle: number, uid: number, gid: number): void;

  // Time
  readonly workerRealtimeClock?: RealtimeClockBinding;
  clockGettime(clockId: number): { sec: number; nsec: number };

  // Networking (optional — only needed for AF_INET support)
  network?: NetworkIO;
}

export interface GuestTcpPeer {
  readonly pid: number;
  readonly uid: number;
  readonly gid: number;
}

export interface NetworkAddress {
  addr: Uint8Array;
  port: number;
}

export interface TcpConnectionPeer {
  send(data: Uint8Array, flags: number): number;
  recv(maxLen: number, flags: number): Uint8Array;
  /**
   * Report what this engine can observe about the connection, as a
   * `NET_READINESS` fact word (`host/src/generated/abi.ts`).
   *
   * This is deliberately *not* `revents`. Deciding which of
   * POLLIN/POLLOUT/POLLERR/POLLHUP belongs in `revents` is a POSIX decision
   * and the kernel makes it, in `runtime_core::net_readiness`. Report facts
   * here and nothing else.
   */
  readiness?(): number;
  readinessGeneration?(direction: number): bigint;
  /** Disable one or both directions without resetting the connection. */
  shutdown(how: number): void;
  /** Orderly close: flush/FIN the write half and orphan the receive half. */
  close(): void;
  /** Abort immediately and make both peers observe a connection reset. */
  abort(): void;
}

export interface TcpListenTarget<OpenContext = undefined> {
  accept(peer: TcpConnectionPeer, local: NetworkAddress, remote: NetworkAddress, context?: OpenContext): number;
}

export interface UdpDatagram {
  srcAddr: Uint8Array;
  srcPort: number;
  dstAddr: Uint8Array;
  dstPort: number;
  data: Uint8Array;
}

export interface UdpReceiveTarget {
  /** Kernel-owned receive domain. The kernel validates bind conflicts and
   * demultiplexes multicast to all matching sockets in this domain. A fabric
   * delivers each group packet only once per domain, even with reused ports. */
  readonly kernelReceiver?: string;
  receive(datagram: UdpDatagram): number;
}

/** A real connected-computer name, never a synthetic Internet lookup result. */
export interface ConnectedComputerName {
  readonly canonicalName: string;
  readonly hostname: string;
  readonly address: Uint8Array;
}

export interface NetworkIO {
  /** Complete owned snapshots of the live membership table, including aliases. */
  connectedComputerNames?(): readonly ConnectedComputerName[];
  /** Changes are coalesced outside network mutation; unsubscribe before disposal. */
  onConnectedComputerNamesChanged?(listener: () => void): () => void;
  /** IPv4 address owned by this guest network stack, when known. */
  readonly localAddress?: Uint8Array;
  /** True when this binding belongs to a virtual link. The runtime must not
   * also open the same port in the physical host's TCP namespace. */
  ownsTcpListener?(addr: Uint8Array): boolean;
  /**
   * Netmask of the link `localAddress` is on, in network byte order. A
   * stack that reports an address must report its netmask: the kernel
   * derives the interface's flags and broadcast address from the pair.
   */
  readonly localNetmask?: Uint8Array;
  /** Select a real routed UDP source; positive errno when no route exists. */
  udpSourceAddress?(destination: Uint8Array): Uint8Array | number;
  connect(handle: number, addr: Uint8Array, port: number, source?: NetworkAddress, peer?: GuestTcpPeer): void;
  /** 0 = connected, positive errno = failed, -11 = still pending (EAGAIN). */
  connectStatus(handle: number): number;
  send(handle: number, data: Uint8Array, flags: number): number;
  recv(handle: number, maxLen: number, flags: number): Uint8Array;
  /**
   * Report what this engine can observe about a connection handle, as a
   * `NET_READINESS` fact word (`host/src/generated/abi.ts`).
   *
   * This is deliberately *not* `revents`. Deciding which of
   * POLLIN/POLLOUT/POLLERR/POLLHUP belongs in `revents` is a POSIX decision
   * and the kernel makes it, in `runtime_core::net_readiness`. Report facts
   * here and nothing else.
   *
   * A backend that omits this is reported to the kernel as
   * `NET_READINESS.UNOBSERVABLE`, whose documented handling is
   * wake-every-round with `EAGAIN` from `recv`/`send`.
   */
  readiness?(handle: number): number;
  /** Monotonic notification counter: 0 receive, 1 send. -1 means unavailable. */
  readinessGeneration?(handle: number, direction: number): bigint;
  /** Actual local endpoint of a connected stream, when the host exposes it. */
  localEndpoint?(handle: number): NetworkAddress;
  /** Disable stream directions while preserving the connection handle. */
  shutdown?(handle: number, how: number): void;
  close(handle: number): void;
  getaddrinfo(hostname: string): Uint8Array; // Returns 4-byte IPv4
  listenTcp?(listenerId: string, addr: Uint8Array, port: number, target: TcpListenTarget): number;
  closeTcpListener?(listenerId: string): void;
  bindUdp?(endpointId: string, addr: Uint8Array, port: number, target: UdpReceiveTarget): number;
  unbindUdp?(endpointId: string): void;
  sendDatagram?(datagram: UdpDatagram): number;
}
