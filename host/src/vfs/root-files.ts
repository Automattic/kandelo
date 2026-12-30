/**
 * What `/` is made of, as far as the host has it: the bytes of its image, the
 * files of a saved computer, and downloads of what the image only names.
 *
 * The kernel reads the image, keeps what changed, and decides about every
 * download and every write (`runtime_core::rootfs`, `saved_computer` and
 * `resolved`). This gives it bytes and time, and tells others what came of it.
 */
import { bytesToHex } from "@noble/hashes/utils.js";
import { hostFilePositionToSafeNumber } from "../program/file-offset";
import {
  DISK_DONE_MOUNTED, DISK_DONE_NO_GENERATION, DISK_DONE_OLDER_FORMAT, DISK_DONE_STOPPED, DISK_DONE_UNCONFIRMED,
  DISK_DONE_UNFINISHED, DISK_STORAGE_FULL, DISK_STORAGE_LOW, ERRNO,
} from "../generated/abi";
import { negErrno } from "../program/host-file-records";
import type { KernelInstance } from "../kernel/instance";
import type { KernelEntries, KernelWorkerEntryContext } from "../kernel/entries";
import { isKernelExportFailure } from "../kernel/entry-gate";
import { KernelScratchError, validateKernelScratchRegionOwnership } from "../kernel/scratch";
import type { ResolutionKernel, RootfsResolution } from "./deferred-fetch";
import { DiskFiles } from "./disk-files";
import { isImageIntegrity, type ImageIntegrity } from "./image-integrity";
import type { ResolvedStore } from "./resolved-store";
import {
  NoValidOverlayGenerationError, OlderComputerError, type SavedComputerOptions, UnconfirmedDiskError, UnfinishedDiskError,
} from "./saved-computer";
import {
  materializeTemporaryImage, memoryImageStorage, reportImageHashing, reportImageWrites,
  type StagedRootfsImageProgress, type StagedRootfsImageStorage, type TemporaryImageStorage,
} from "./staged-rootfs-image";

/** The bits of `host_kernel_wake`. */
const WAKE = { background: 1, settled: 2, quiet: 4 } as const;

export interface RootSource {
  /** Its bytes must not change. The kernel reads them as long as it runs, but
   * not on a saved computer that has its own disk already. */
  readonly image?: {
    readonly length: number;
    /** Read at a position of the image; 0 at its end. */
    read(offset: number, into: Uint8Array): number;
    /** What the image must be. The kernel checks it. */
    readonly integrity?: ImageIntegrity;
  };
  readonly nosuid: boolean;
  /** Fetches what the image only names, and where the kernel keeps that. */
  readonly resolution: RootfsResolution;
  readonly store: ResolvedStore;
  /** Where this deployment has a file that the image names, for an export. */
  address(uri: string): URL;
  /** Fetch nothing any more. */
  dispose(): void;
}

/** What this needs of the kernel worker. */
export interface RootFilesHost {
  readonly entries: KernelEntries;
  kernel(): KernelInstance;
  /** Do what a call left behind for others. */
  settle(entry: KernelWorkerEntryContext): void;
  /** The kernel failed, and answers nothing any more. */
  failed(): boolean;
  /** Stop the kernel: nobody knows what the disk has. */
  fail(error: Error): void;
  report(message: string): void;
}

type ExportProgress = (progress: StagedRootfsImageProgress) => void;

export class RootFiles {
  readonly #host: RootFilesHost;
  #source: RootSource | null = null;
  #disk: { readonly journaled: boolean } | null = null;
  #formatVersion: number | undefined;
  #statLeases = false;
  /** Whoever waits for the kernel to open the disk or to stop compacting it. */
  #diskWaiters: { resolve(): void; reject(error: Error): void }[] = [];
  /** Whether a download or its check is under way, as the kernel said last. */
  #fetching = false;
  readonly #fetchWaiters = new Set<() => void>();
  #stepScheduled = false;
  #alarm: ReturnType<typeof setTimeout> | undefined;

  constructor(host: RootFilesHost) {
    this.#host = host;
  }

  /** Say what `/` is made of, before the kernel starts. */
  use(source: RootSource): void {
    const { image } = source;
    if (image?.integrity !== undefined && !isImageIntegrity(image.integrity)) {
      throw new Error("rootfs image integrity metadata is invalid");
    }
    if (image !== undefined && (!Number.isSafeInteger(image.length) || image.length <= 0)) {
      throw new Error("rootfs image length must be a positive safe integer");
    }
    this.#source?.dispose();
    this.#source = source;
  }

  /** Whether the kernel has `/`, and not a directory of the host. */
  get inKernel(): boolean { return this.#source !== null; }

  /** Whether the kernel keeps `/` in the files of a saved computer. */
  get saved(): boolean { return this.#disk !== null; }

  get journaled(): boolean { return this.#disk?.journaled === true; }

  get formatVersion(): number | undefined { return this.#formatVersion; }

  /** Whether a program may keep what `stat` said until the kernel takes it back. */
  get statLeases(): boolean { return this.#statLeases; }

  /** Let the kernel, which is about to start, read all this. Returns what its
   * start record says of it. */
  lend(savedComputer: SavedComputerOptions | undefined) {
    const kernel = this.#host.kernel(), source = this.#source, image = source?.image;
    if (source !== null) {
      kernel.setRootfsResolution(source.resolution, source.store);
      kernel.setRootfsExportLazyResolver((uri) => source.address(uri));
    }
    if (image !== undefined) {
      kernel.setRootfsImageProvider((offset, into) => {
        const start = Number(offset);
        if (!Number.isSafeInteger(start) || start < 0) return -ERRNO.EINVAL;
        return start >= image.length ? 0 : image.read(start, into);
      });
    }
    if (savedComputer !== undefined) this.#lendDisk(savedComputer);
    return {
      image: image && { length: image.length, integrity: image.integrity ?? null },
      nosuid: source?.nosuid === true,
    };
  }

  #lendDisk({ directory, onStorage, report }: SavedComputerOptions): void {
    const kernel = this.#host.kernel();
    const files = new DiskFiles(kernel.openFiles, directory, {
      name: (request, name) => this.#later("disk file name", (entry) => {
        const bytes = new TextEncoder().encode(name);
        return this.#withBytes(entry, "kernel_disk_name", request, bytes);
      }),
      reply: (request, answer) => this.#later("disk file answer", (entry) => {
        const reply = entry.instance.exports.kernel_disk_reply as (request: number, answer: number) => number;
        const status = reply(request, answer);
        // It can have ended an operation, and with it the kernel sets when it
        // looks at the disk again. No program may make a call before that.
        this.#host.settle(entry);
        return status;
      }),
    }, negErrno);
    kernel.setDisk({
      files,
      note: report,
      storage: (left) => onStorage?.(
        left === DISK_STORAGE_FULL ? "full" : left === DISK_STORAGE_LOW ? "low" : "enough"),
      done: (operation, how, detail, reason) => this.#diskDone(operation, how, detail, reason),
    });
  }

  /** The kernel has `/` now: ask what it mounted. */
  mounted({ exports }: WebAssembly.Instance): void {
    if (!this.inKernel) return;
    this.#formatVersion = (exports.kernel_rootfs_format_version as () => number)() >>> 0 || undefined;
    this.#statLeases = (exports.kernel_rootfs_supports_stat_lease as () => number)() === 1;
  }

  /** What the kernel does with the disk is over, or failed. */
  diskIdle(): Promise<void> {
    return new Promise((resolve, reject) => { this.#diskWaiters.push({ resolve, reject }); });
  }

  /** `host_disk_done`. This runs inside a kernel call, so everything that follows waits for a later turn. */
  #diskDone(operation: number, how: number, detail: number, reason: string): void {
    const opening = operation === 0;
    const failure = how === DISK_DONE_MOUNTED ? null : this.#diskFailure(how, detail, reason);
    if (failure === null) this.#disk = { journaled: detail === 1 };
    void Promise.resolve().then(() => {
      if (failure instanceof UnconfirmedDiskError) this.#host.fail(failure);
      if (opening && failure === null) {
        this.#host.entries.ask("adopt the mounted filesystem", ({ instance }) => this.mounted(instance));
      }
      if (!opening && failure !== null && how !== DISK_DONE_STOPPED) {
        this.#host.report(`The disk could not be compacted: ${failure}`);
      }
      this.#endDiskWaits(failure);
    });
  }

  #endDiskWaits(failure: Error | null): void {
    for (const { resolve, reject } of this.#diskWaiters.splice(0)) failure === null ? resolve() : reject(failure);
  }

  #diskFailure(how: number, errno: number, reason: string): Error {
    const cause = this.#host.kernel().openFiles.failure;
    if (how === DISK_DONE_NO_GENERATION) return new NoValidOverlayGenerationError({ cause });
    if (how === DISK_DONE_OLDER_FORMAT) return new OlderComputerError();
    if (how === DISK_DONE_UNFINISHED) return new UnfinishedDiskError();
    if (how === DISK_DONE_UNCONFIRMED) return new UnconfirmedDiskError(cause ?? new Error(`errno ${errno}`));
    const error = new KernelScratchError(reason, how === DISK_DONE_STOPPED ? ERRNO.ESHUTDOWN : errno);
    return Object.assign(error, cause === undefined ? {} : { cause }, errno === ERRNO.ENOSPC ? { code: "ENOSPC" } : {});
  }

  /** Write everything that a saved computer has only in memory. */
  sync(): void {
    if (!this.inKernel) return;
    const status = this.#host.entries.ask("sync rootfs persistence", ({ instance }) =>
      (instance.exports.kernel_rootfs_sync_persistence as () => number)());
    if (status !== 0) throw new Error(`rootfs persistence sync failed (errno ${-status})`);
  }

  /** Start no compaction any more, and wait for the one under way. */
  async stopCompacting(): Promise<void> {
    if (!this.saved || this.#host.failed()) return;
    const running = this.#host.entries.ask("stop compacting", ({ instance }) =>
      (instance.exports.kernel_disk_stop as () => number)());
    // Its end was reported already.
    if (running === 1) await this.diskIdle().catch(() => {});
  }

  /** Fetch nothing any more. */
  stopFetching(): void {
    this.#source?.dispose();
    clearTimeout(this.#alarm);
    // What waits for its next try gets its error now.
    if (this.#fetching) this.#scheduleStep();
  }

  /** The kernel failed: nobody gets an answer from it any more. */
  close(error: Error): void {
    this.#endDiskWaits(error);
  }

  /**
   * How a download gives the kernel its bytes and its end. Each call is one
   * kernel entry, on a later task and in order with all others.
   *
   * WHY: a transfer runs between system calls, audio frames and timers. A
   * direct call could find others waiting to enter, which the gate refuses, and
   * the bytes would be lost. Later tasks also let other work go on between the
   * pieces of one large resource.
   */
  readonly fetched: ResolutionKernel = {
    resolveData: (request, bytes) => this.#later("deferred resolution data", (entry) =>
      this.#withBytes(entry, "kernel_resolve_data", request, bytes)),
    resolveEnd: (request, status, retryAfterMs) => this.#later("deferred resolution end", ({ instance }) =>
      (instance.exports.kernel_resolve_end as (request: number, status: number, retryAfterMs: number) => number)(
        request, status, retryAfterMs ?? 0xffff_ffff)),
  };

  #withBytes(
    entry: KernelWorkerEntryContext, name: "kernel_disk_name" | "kernel_resolve_data", request: number, bytes: Uint8Array,
  ): number {
    const { scratch, instance } = this.#host.entries.memory();
    const { region } = validateKernelScratchRegionOwnership(scratch, instance, "bytes for /");
    return region.withLease((lease) => {
      lease.copyFrom(bytes, 0, 0, bytes.byteLength);
      return lease.invokeKernelExportScoped(entry.scope, name,
        [request, lease.exportPointer(0, bytes.byteLength), bytes.byteLength]);
    });
  }

  /** The answer to `call`, which enters the kernel on a later task. After the
   * kernel failed there is none. */
  #later(label: string, call: (entry: KernelWorkerEntryContext) => number): Promise<number> {
    return new Promise((resolve, reject) => {
      setImmediate(() => {
        this.#host.entries.run(label, (entry) => {
          try {
            resolve(call(entry));
          } catch (error) {
            reject(error);
            if (isKernelExportFailure(error)) throw error;
          }
          return undefined;
        });
      });
    });
  }

  /** `host_kernel_wake`. This runs inside a kernel call, so it only notes and schedules. */
  wake(events: number): void {
    if ((events & WAKE.background) !== 0) {
      this.#fetching = true;
      this.#scheduleStep();
    }
    if ((events & WAKE.quiet) !== 0) this.#fetching = false;
    if ((events & (WAKE.settled | WAKE.quiet)) !== 0) for (const go of [...this.#fetchWaiters]) go();
  }

  /** `host_kernel_alarm`, under the same limits. */
  alarm(milliseconds: number): void {
    this.#fetching = true;
    clearTimeout(this.#alarm);
    this.#alarm = setTimeout(() => this.#scheduleStep(), Math.min(milliseconds, 0x7fff_ffff));
  }

  /** Let the kernel do one small step of its background work, on a task of its
   * own, and the next after that. Other work goes on in between. */
  #scheduleStep(): void {
    if (this.#stepScheduled) return;
    this.#stepScheduled = true;
    setImmediate(() => {
      this.#host.entries.run("kernel background step", ({ instance }) => {
        this.#stepScheduled = false;
        try {
          this.wake((instance.exports.kernel_background_step as () => number)());
        } catch (error) {
          if (isKernelExportFailure(error)) throw error;
          this.wake(WAKE.quiet);
          console.error("Kernel background step failed", error);
        }
        return undefined;
      });
    });
  }

  /**
   * When the next download has arrived or failed, or null if none is under way.
   * For a reader in this Worker that got `EAGAIN`. It always ends: the kernel
   * gives up on a silent source.
   */
  nextFetched(): Promise<void> | null {
    if (!this.#fetching) return null;
    return new Promise((resolve) => {
      const go = () => {
        this.#fetchWaiters.delete(go);
        resolve();
      };
      this.#fetchWaiters.add(go);
    });
  }

  ioMemory(): { used: number; limit: number } {
    return this.#host.entries.ask("read rootfs I/O memory", ({ instance }) => ({
      used: (instance.exports.kernel_rootfs_io_used_bytes as () => number)(),
      limit: (instance.exports.kernel_rootfs_io_limit_bytes as () => number)(),
    }));
  }

  /** The image as bytes. Nothing may run meanwhile. */
  async exportBytes(openTemporary: () => TemporaryImageStorage | Promise<TemporaryImageStorage>) {
    // An unsaved computer may have no place for files.
    const file = this.saved ? await openTemporary() : memoryImageStorage();
    return materializeTemporaryImage(file, (storage) => this.#writeImage(storage).length);
  }

  /** Write an image that starts on another deployment. Programs may stay alive. */
  exportPortable(storage: StagedRootfsImageStorage, onProgress?: ExportProgress): number {
    return this.#writeImage(storage, { portable: true, onProgress }).length;
  }

  /** Write an image for this deployment. Nothing may run meanwhile. */
  exportTo(storage: StagedRootfsImageStorage, onProgress?: ExportProgress): ImageIntegrity {
    return this.#writeImage(storage, { digest: true, onProgress });
  }

  /**
   * Have the kernel write its live `/` as an image. It writes a volume at
   * positions of its own and reads parts back, so this needs storage and not a
   * stream. With `digest`, the kernel then reads the whole image once more, and
   * the result names its bytes.
   */
  #writeImage(
    destination: StagedRootfsImageStorage,
    { portable = false, digest = false, onProgress }: { portable?: boolean; digest?: boolean; onProgress?: ExportProgress } = {},
  ): ImageIntegrity {
    if (destination.getSize() !== 0) throw new Error("rootfs export requires an empty staging file");
    const { entries } = this.#host, { openFiles } = this.#host.kernel();
    let storage = onProgress === undefined ? destination : reportImageWrites(destination, onProgress);
    let imageSha256 = "";
    openFiles.failure = undefined;
    const handle = openFiles.add({
      len: () => storage.getSize(),
      readExactAt: (offset, bytes) => storage.readExactAt(hostFilePositionToSafeNumber(offset), bytes),
      writeAllAt: (offset, bytes) => storage.writeAllAt(hostFilePositionToSafeNumber(offset), bytes),
      truncate: (length) => storage.setSize(hostFilePositionToSafeNumber(length)),
      flush: () => storage.flush(),
      close() {}, // The caller owns the staging file.
    });
    let status: number;
    try {
      const memory = entries.memory();
      status = entries.ask("write rootfs image", ({ instance, scope }) => {
        const write = instance.exports.kernel_rootfs_export_image as (handle: number, portable: number) => number;
        const written = write(handle, portable ? 1 : 0);
        if (written !== 0 || !digest) return written;
        if (onProgress !== undefined) {
          const total = destination.getSize();
          onProgress({ phase: "writing", completed: total, total });
          storage = reportImageHashing(destination, onProgress);
        }
        const { region } = validateKernelScratchRegionOwnership(memory.scratch, memory.instance, "digest of /");
        return region.withLease((lease) => {
          const read = lease.invokeKernelExportScoped(scope, "kernel_rootfs_storage_digest",
            [handle, lease.exportPointer(0, 32), 32]);
          imageSha256 = bytesToHex(lease.copyOut(0, 32));
          return read;
        });
      });
    } finally {
      openFiles.release(handle);
    }
    if (openFiles.failure !== undefined) throw openFiles.failure;
    if (status !== 0) {
      throw new KernelScratchError(portable && status === -ERRNO.EOPNOTSUPP
        ? "A file is not in the image and has no HTTP or HTTPS address that works elsewhere"
        : `rootfs export failed (errno ${-status})`, -status);
    }
    const length = destination.getSize();
    if (!digest) onProgress?.({ phase: "writing", completed: length, total: length });
    return { length, imageSha256 };
  }
}
