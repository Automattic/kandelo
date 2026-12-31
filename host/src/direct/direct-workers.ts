/**
 * The Workers that run a kernel instance of their own, on the shared kernel
 * memory: what each needs for it, which are there, and what happens when one
 * is gone (docs/in-thread-kernel.md). Each allocates its instance's thread
 * descriptor (stack, TLS, scratch) in kernel memory itself; the kernel keeps
 * the list of those.
 */
import { createWorkerBeginning } from "../supervisor/life-lock";
import type { getKernelInstanceRuntimeAccess } from "../kernel/instance";
import type { KernelEntries, KernelWorkerEntryContext } from "../kernel/entries";
import type { ProcessMemorySource } from "../program/process-memory-views";
import type { RealtimeClockBinding } from "../vfs/time";
import type { KernelConfig, PlatformIO } from "../shared/types";
import type { HostMountRoot } from "../vfs/host-lookups";
import type { ImportSignature } from "./wasm-import-signatures";

/** What a Worker needs to instantiate a kernel instance before its process exists. */
export interface DirectKernelPreparation {
  kernelId: number;
  module: WebAssembly.Module;
  memory: WebAssembly.Memory;
  imports: ImportSignature[];
  /** Address of the kernel memory's grow gate (`kernel_memory_grow_gate_addr`). */
  growGate: number;
}

/** What a process Worker needs to run its own kernel instance. */
export interface DirectKernelAttachment extends DirectKernelPreparation {
  pid: number;
  tid: number;
  /** Whether the Worker runs eligible syscalls itself, or sends all of them to the kernel Worker. */
  syscalls: boolean;
  /**
   * The Worker's owner id: the descriptor this attach creates belongs to it,
   * and it is the thread's kernel lock identity (2 to 2^31 - 1).
   */
  owner: number;
  /**
   * The Web Lock the Worker holds while it can run kernel code; the Worker
   * supervisor watches it (host/src/supervisor/life-lock.ts).
   */
  lifeLock: string;
  /** Settles whether the Worker runs anything (`createWorkerBeginning`). */
  beginning: Int32Array;
  clock: {
    timeOrigin: number;
    /** The shared realtime clock; absent when the host supplies its own time. */
    realtime?: RealtimeClockBinding;
    /** Used without `realtime`: realtime minus monotonic when attached. */
    realtimeMinusMonotonicNs: bigint;
  };
  /** The host directories the Worker can look names up in itself, if any. */
  hostRoots?: readonly HostMountRoot[];
  /** The open files there that it can use itself (vfs/host-file-table.ts). */
  hostFiles?: SharedArrayBuffer;
}

export interface DirectWorkersHost {
  readonly entries: KernelEntries;
  readonly config: KernelConfig;
  readonly io: PlatformIO;
  access(): ReturnType<typeof getKernelInstanceRuntimeAccess>;
  realtimeClock(): RealtimeClockBinding | undefined;
  /** Do what calls in other Workers left behind. */
  settle(entry: KernelWorkerEntryContext): void;
  /** The kernel can no longer be trusted. */
  fail(error: Error): void;
  failed(): boolean;
}

/** One Worker. A `vfork` child has its parent's memory under a pid of its own. */
interface Owner {
  readonly pid: number;
  readonly tid: number;
  readonly space: ProcessMemorySource;
}

/**
 * Identifies one kernel memory, so a Worker never attaches an instance it
 * prepared on another (a kernel Worker can boot a new kernel).
 */
const kernelIds = new WeakMap<WebAssembly.Memory, number>();
let lastKernelId = 0;

export class DirectWorkers {
  readonly #host: DirectWorkersHost;
  readonly #memory: () => WebAssembly.Memory | null;
  /** By the number under which each takes the kernel lock. */
  readonly #owners = new Map<number, Owner>();
  #lastOwner = 1;
  /**
   * Names this kernel's life locks (`DirectKernelAttachment.lifeLock`). Web
   * Locks are shared by every kernel of an origin (browser) or process
   * (Node), so a per-realm counter could name another kernel's Worker.
   */
  readonly #lifeLockScope = globalThis.crypto.randomUUID();
  #listening = false;

  /** `memory` is null as long as there is no kernel. */
  constructor(host: DirectWorkersHost, memory: () => WebAssembly.Memory | null) {
    this.#host = host;
    this.#memory = memory;
  }

  /**
   * Whether process and pthread Workers may run eligible syscalls in their
   * own kernel instance: `KernelConfig.directSyscalls` (default true), and on
   * Node `KANDELO_DIRECT_SYSCALLS=0` turns it off. Off, each links the syscall
   * submit module's channel export (host/src/program/syscall-submit.ts); a Worker's
   * kernel instance then only helps its program to fork.
   */
  get syscallsEnabled(): boolean {
    return this.#host.config.directSyscalls !== false
      && (globalThis as { process?: { env?: Record<string, string | undefined> } }).process?.env
        ?.KANDELO_DIRECT_SYSCALLS !== "0";
  }

  /**
   * What a spare Worker needs to instantiate a kernel instance before it is
   * given a process (`prepareDirectKernel` in direct-kernel-instance.ts), or
   * undefined when this kernel cannot run in a Worker.
   */
  preparation(): DirectKernelPreparation | undefined {
    const access = this.#host.access();
    const module = access.module();
    const memory = this.#memory();
    const growGate = access.directGrowGate();
    if (module === null || access.directTls() === null || memory === null || growGate === null) return undefined;
    let kernelId = kernelIds.get(memory);
    if (kernelId === undefined) kernelIds.set(memory, kernelId = ++lastKernelId);
    return { kernelId, module, memory, imports: access.directImports() ?? [], growGate };
  }

  /**
   * What the Worker of thread `tid` needs to run its own kernel instance, for
   * direct syscalls and for its side of fork, or undefined when this kernel
   * cannot. Nothing is allocated here: the Worker attaches when it first
   * needs it (direct-kernel-instance.ts).
   */
  attachment(pid: number, tid: number, space: ProcessMemorySource): DirectKernelAttachment | undefined {
    const preparation = this.preparation();
    if (preparation === undefined) return undefined;
    const { config, io } = this.#host;
    // 0 means that the lock is free, 1 is this Worker, and bit 31 marks
    // waiters (runtime_core::kernel_sync). A number in use is not given again.
    let owner = this.#lastOwner;
    do owner = owner >= 0x7fff_ffff ? 2 : owner + 1; while (this.#owners.has(owner));
    this.#lastOwner = owner;
    this.#owners.set(owner, { pid, tid, space });
    // The process Worker computes CLOCK_MONOTONIC and CLOCK_REALTIME itself,
    // on this Worker's time base, so a direct clock_gettime agrees with one
    // the channel answers.
    const toNs = (t: { sec: number; nsec: number }): bigint => BigInt(t.sec) * 1_000_000_000n + BigInt(t.nsec);
    const mono = toNs(io.clockGettime(1));
    const real = toNs(io.clockGettime(0));
    return {
      ...preparation, pid, tid, owner,
      // The syscall log prints each channel call as the kernel Worker serves
      // it; a direct call never passes through here, so while the log covers
      // wasm32 processes (the only ones that call directly) every call takes
      // the channel and the log stays complete.
      syscalls: this.syscallsEnabled && !config.enableSyscallLog && config.syscallLogPtrWidth !== 4,
      lifeLock: `kandelo-worker-life:${this.#lifeLockScope}:${owner}`,
      beginning: createWorkerBeginning(),
      clock: {
        timeOrigin: performance.timeOrigin,
        realtime: this.#host.realtimeClock(),
        realtimeMinusMonotonicNs: real - mono,
      },
      hostRoots: io.lookupRoots?.(),
      hostFiles: io.openFiles,
    };
  }

  /** The process (and thread) of Worker `owner`, for failure messages. */
  nameOf(owner: number): string | undefined {
    const worker = this.#owners.get(owner);
    if (worker === undefined) return undefined;
    const { pid, tid } = worker;
    return tid === pid ? `process ${pid}'s Worker` : `the Worker of thread ${tid} of process ${pid}`;
  }

  #of(pid: number, space: ProcessMemorySource, tid?: number): number[] {
    return [...this.#owners].filter(([, owner]) =>
      owner.pid === pid && owner.space === space && (tid === undefined || owner.tid === tid)).map(([number]) => number);
  }

  /**
   * The Worker of thread `tid` of generation (`pid`, `space`), or without
   * `tid` each of its Workers, has ended or failed. If it still holds the
   * kernel lock it died inside kernel code, and the kernel state it was
   * changing is unknown: poison the lock, fail the kernel, and return true.
   *
   * The Worker supervisor has already poisoned the lock for such a Worker
   * before it forwarded the event (host/src/supervisor/supervisor.ts), which
   * also ended any wait for the lock here; this names the process when the
   * kernel Worker was not waiting. Call it before any kernel entry made on
   * that Worker's behalf, which would trap on the poisoned lock. Lock-free:
   * it reads the lock word and touches only the lock's atomics.
   */
  failIfHeldLock(pid: number, space: ProcessMemorySource, tid?: number): boolean {
    const access = this.#host.access();
    if (!this.#of(pid, space, tid).some((owner) => access.directPoisonIfHolder(owner))) return false;
    this.#host.fail(new Error(
      `${tid === undefined || tid === pid ? `process ${pid}'s` : `thread ${tid} of process ${pid}: its`} Worker ended `
      + "while holding the kernel lock inside a direct syscall; the kernel state it was changing is unknown",
    ));
    return true;
  }

  /**
   * Free what the Workers of the generation (`pid`, `space`), or only that of
   * its thread `tid`, have in kernel memory. They are gone. That includes the
   * image that an exec replaced, which the kernel never detaches.
   */
  release(pid: number, space: ProcessMemorySource, tid?: number): void {
    // Checked before the locked entry below.
    if (this.failIfHeldLock(pid, space, tid)) return;
    const owners = this.#of(pid, space, tid);
    if (owners.length === 0) return;
    this.#host.entries.run(`direct descriptor release pid=${pid}${tid === undefined ? "" : ` tid=${tid}`}`, (entry) => {
      this.#free(entry, owners);
      return undefined;
    });
  }

  /** The same for a whole generation and a caller that is in the kernel. */
  releaseWithin(entry: KernelWorkerEntryContext, pid: number, space: ProcessMemorySource): void {
    this.#free(entry, this.#of(pid, space));
  }

  #free({ instance }: KernelWorkerEntryContext, owners: readonly number[]): void {
    const release = instance.exports.kernel_direct_release_owner as ((owner: number) => number) | undefined;
    for (const owner of owners) if (this.#owners.delete(owner)) release?.(owner);
  }

  /** Hear from now on when calls in other Workers leave something to do. */
  listen(): void {
    if (this.#host.access().directTls() === null) return;
    this.#host.entries.run("direct syscall doorbell setup", ({ instance }) => {
      this.listenAt((instance.exports.kernel_direct_doorbell_addr as () => number)());
      return undefined;
    });
  }

  /** They ring at `address`. */
  listenAt(address: number): void {
    const memory = this.#memory();
    if (this.#listening || address === 0 || memory === null) return;
    // The doorbell is a static in low kernel memory, so a view of the current
    // buffer stays valid when the memory grows. The kernel reported its
    // address; a misaligned or out-of-range one is a broken kernel artifact.
    if (address % 4 !== 0 || address + 4 > memory.buffer.byteLength) {
      throw new Error(`kernel direct doorbell address ${address} is outside kernel memory`);
    }
    this.#listening = true;
    const words = new Int32Array(memory.buffer);
    const index = address >>> 2;
    const listen = (seen: number): void => {
      if (this.#host.failed()) return;
      const waited = Atomics.waitAsync(words, index, seen);
      const next = waited.async ? waited.value : Promise.resolve("not-equal");
      void next.then(() => {
        // Read before the drain, which may also run later: a ring that comes
        // after this can leave work the drain does not see, and the program
        // may sleep until the next one.
        const rung = Atomics.load(words, index);
        this.#host.entries.run("direct syscall doorbell", (entry) => {
          this.#host.settle(entry);
          return undefined;
        });
        listen(rung);
      });
    };
    listen(Atomics.load(words, index));
  }
}
