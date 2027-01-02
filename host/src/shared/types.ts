import type { PcmTransportMode } from "../audio/pcm-transport";
import type { HostMountRoot } from "../vfs/host-lookups";
import type { RealtimeClockBinding } from "../vfs/time";

export interface KernelConfig {
  /**
   * The kgpu GPU worker this kernel worker may start (`kgpu/kgpu-host.ts`).
   * Absent, or with renderer "null", the kernel has no renderer and guest
   * context creation answers ENODEV.
   */
  kgpu?: import("../kgpu/kgpu-host").KgpuHostConfig;
  /**
   * Starts the kernel's fork resume generator Worker (`program/fork-resume-service.ts`),
   * which the kernel worker starts when a Worker first connects to it.
   * Absent, every on-demand fork resume that needs the generator fails.
   */
  forkResumeServiceWorker?: () => import("../program/fork-resume-service").ForkResumeServiceWorker;
  /**
   * [RUNTIME-WORKAROUND: JSC-TERMINATE-WASM-LOOP]
   * Starts the kernel's retirement checks rewriter Worker
   * (`kernel/retirement-checks-service.ts`). Set only on an engine whose
   * `Worker.terminate()` does not stop a Wasm loop, which is
   * JavaScriptCore; absent, programs run as they were built. No Node.js
   * host sets it: V8 stops the loop.
   */
  retirementChecksWorker?: () => import("../kernel/retirement-checks-service").RetirementChecksWorker;
  /** What the GPU worker can do, for an embedder that runs it itself. */
  gpu?: { readonly runs: boolean; readonly renders: boolean };
  /** The most memory a process may have, in pages. */
  maxProcessPages?: number;
  /** The most processes and threads at once, if the engine has a limit that it does not tell. */
  mostTasks?: number;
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
  /**
   * Publish guest TCP listeners as native ports where the host can: those on
   * the guest's loopback address on the host system's 127.0.0.1, others on all
   * its addresses. Off unless set.
   */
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
   * see `shared/runtime-memory-profile.ts`.
   */
  kernelMaxPages?: number;
  /** The most bytes for what the kernel keeps of files' names and attributes.
   * Absent, an eighth of its memory, up to 64 MiB. */
  rootfsMetadataBytes?: number;
  /** The memory for all memory groups. Absent, there are none. */
  memoryGroups?: import("./memory-group-launch").MemoryGroupComputerOptions & {
    /** Whether a group's memory has its full size from the start. */
    readonly provisionAtConstruction?: boolean;
  };
  /** The Kandelo exchange: whether the kernel may start the image's agent when
   * one is needed. */
  exchange?: { readonly activation?: "on-demand" | "off" };
  /** Who plays the sound: the host, or the kernel into nothing. */
  sound?: PcmTransportMode;
  /**
   * Deterministic image-build mode, for kernels an image builder boots while
   * building a VFS image: `CLOCK_REALTIME` counts up from `epochSeconds` and
   * all entropy comes from a stream seeded by `seed`, so the software the
   * build runs writes the same bytes every time. Seeded entropy is public;
   * never set this for a computer a person uses. Only the Node host's image
   * builders set it (`NodeComputer`'s `imageBuildDeterminism`); the browser
   * host has no way to. See `crates/runtime-core/src/image_build_determinism.rs`.
   */
  imageBuildDeterminism?: ImageBuildDeterminism;
  /**
   * Processors the computer reports to its programs through `sysconf` and
   * `sched_getaffinity`, so `nproc` and `make -j$(nproc)` see them: the
   * processors the host can run guest workers on. The kernel clamps it to
   * 1..32. Absent, the computer has one processor.
   */
  cpuCount?: number;
  /**
   * The host system's memory and load as of now, for `sysinfo` and `/proc`.
   * Absent, the kernel reports the memory that programs may have together and
   * works out the load from their CPU time. Image builders leave it absent:
   * what they report must not depend on the building machine.
   */
  computerUsage?: () => ComputerUsage | undefined;
}

/** The host system's memory and load. See {@link KernelConfig.computerUsage}. */
export interface ComputerUsage {
  /** Bytes of memory the host system has. */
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

/** What [`HostFiles.lstatComponents`] found. */
export interface ComponentWalk {
  stats: StatResult[];
  /** The error looking up the name after the last of `stats` failed with. */
  stopped?: unknown;
  anchor: number;
}

/** The mode and owner guests see on a mounted directory itself. */
export interface MountRootAttributes {
  mode: number;
  uid: number;
  gid: number;
}

/**
 * Host directories the kernel can mount. A host without any implements none of
 * this, and the kernel never asks, because no path reaches a mount that does
 * not exist.
 */
export interface HostFiles {
  close(handle: number): number;
  read(
    handle: number,
    buffer: Uint8Array,
    offset: HostFileOffset,
    length: number,
  ): number;
  write(
    handle: number,
    buffer: Uint8Array,
    offset: HostFileOffset,
    length: number,
  ): number;
  /** Write at the end of the file as the host's own `O_APPEND` does. */
  append(handle: number, buffer: Uint8Array, length: number): number;
  fstat(handle: number): StatResult;
  /** Filesystem identity and set-ID policy bound to this exact open handle. */
  fstatfs(handle: number): StatfsResult;
  fpathconf(handle: number, name: number): PathconfValue;

  // Directory-relative operations.
  //
  // The kernel owns the POSIX namespace. It resolves mount routing, `..`, and
  // symlink chains itself, then asks this host to resolve exactly ONE path
  // component relative to a directory handle this host previously issued. No
  // method here ever receives a guest path, a mount prefix, a `..`, or a
  // symlink chain, and `name` is always a single component (`"."` naming the
  // directory itself).

  /**
   * Directory handles naming each mount's root, published to the kernel at
   * boot as the anchors for its per-component walks.
   */
  foreignMountRoots(): { prefix: string; handle: number; readOnly: boolean; attributes?: MountRootAttributes }[];
  /**
   * The same roots as directories of the native file system, if every Worker
   * of this host can look names up in them. A program's in-thread kernel then
   * does (direct/host-lookup-imports.ts).
   */
  lookupRoots?(): readonly HostMountRoot[];
  /** The files of those directories that every Worker can use (vfs/host-file-table.ts). */
  readonly openFiles?: SharedArrayBuffer;

  /**
   * Open one component relative to a directory handle. `O_DIRECTORY` yields
   * another directory handle; anything else yields a file handle. Both share
   * one id space and are released by `close`.
   */
  openat(dirHandle: number, name: string, flags: number, mode: number): number;
  /** `AT_SYMLINK_NOFOLLOW` describes a symlink rather than its target. */
  fstatat(dirHandle: number, name: string, flags: number): StatResult;
  /**
   * `fstatat(..., AT_SYMLINK_NOFOLLOW)` of each plain name in
   * turn, each in the directory the name before it named, for a run of
   * names the kernel's path walk is about to look up one by one. Stops after
   * a non-directory or at the first failure (`stopped`), so it follows no
   * symlink and reaches exactly what the per-name calls would. `anchor` is a
   * new directory handle for the directory holding the last name looked up,
   * or -1 when that is `dirHandle`.
   */
  lstatComponents(dirHandle: number, names: readonly string[]): ComponentWalk;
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
  /**
   * A guest gave the entry this mode. Returns whether the native change time
   * is now the time of that change.
   */
  fchmodat(dirHandle: number, name: string, mode: number): boolean;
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
  /** {@link fchmodat} for an open handle. */
  fchmod(handle: number, mode: number): boolean;
  /** {@link utimensatAt} for an open handle. */
  futimens(handle: number, atimeSec: number, atimeNsec: number, mtimeSec: number, mtimeNsec: number): void;
}

export interface PlatformIO extends Partial<HostFiles> {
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

export interface UdpDatagram {
  srcAddr: Uint8Array;
  srcPort: number;
  /** 0.0.0.0 for one that arrives stands for the computer's own address. */
  dstAddr: Uint8Array;
  dstPort: number;
  data: Uint8Array;
}

export interface UdpReceiveTarget {
  /** Give the computer a datagram. The kernel finds every socket it is for, so
   * a group packet comes here once, however many sockets share the port. */
  receive(datagram: UdpDatagram): number;
}

/**
 * The connections that a host carries for a computer. The kernel gives each a
 * number and moves its data. A call that has nothing to give or no room throws
 * an `EagainError`; `NetworkIO.changed` then says when to ask again.
 */
export interface NetworkStreams {
  /** 0 = connected, positive errno = failed, -11 = still pending (EAGAIN). */
  connectStatus(handle: number): number;
  /** Take data to send, and return how much of it. */
  send(handle: number, data: Uint8Array): number;
  /** Give data that arrived; nothing is the end of it. */
  recv(handle: number, maxLen: number): Uint8Array;
  /** Where a connection comes from. An address of 0.0.0.0 stands for the
   * computer's own, and without this the kernel chooses a port, too. */
  localEndpoint?(handle: number): NetworkAddress;
  /** Disable stream directions while preserving the connection handle. */
  shutdown?(handle: number, how: number): void;
  /** Release the connection: deliver what is queued and end it in order, or
   * with `reset` drop it and reset the connection. */
  close(handle: number, reset?: boolean): void;
}

export interface NetworkIO extends NetworkStreams {
  /**
   * Set by the kernel's host. To be called when a connection has data, room,
   * an end or an error that it did not have, or is there. 0 stands for the
   * lookups of names.
   */
  changed?: (handle: number) => void;
  /** False if nothing is behind it but services of the host itself. */
  readonly leadsOut?: boolean;
  /** It carries datagrams: `bindUdp`, `unbindUdp` and `sendDatagram` work. */
  readonly takesUdp?: boolean;
  /** No port of a program is opened on the computer. */
  readonly keepsPorts?: boolean;
  connect(handle: number, addr: Uint8Array, port: number, source?: NetworkAddress, peer?: GuestTcpPeer): void;
  /** The IPv4 address of a name. The kernel has seen that it is one that can
   * exist, and no address. */
  getaddrinfo(hostname: string): Uint8Array;
  /** A program's socket has this port. */
  bindUdp?(endpointId: string, port: number, target: UdpReceiveTarget): void;
  unbindUdp?(endpointId: string): void;
  sendDatagram?(datagram: UdpDatagram): number;
}
