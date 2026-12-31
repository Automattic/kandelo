/**
 * The files of one saved computer, for the kernel to use by number.
 *
 * Which file is the disk, and in what order files change, is the kernel's
 * (`runtime-core::saved_computer`). Opening, removing and listing files is
 * asynchronous in a browser, so the kernel gets those answers later.
 */
import { ERRNO } from "../generated/abi";
import type { PersistentOverlayStorage } from "./overlay-storage";

/**
 * What is left of the room for saved computers. `low`: this one's disk can no
 * longer be copied, so it only grows. `full`: storage refused a write.
 */
export type DiskStorage = "enough" | "low" | "full";

/** A saved computer's files, by names relative to it, such as `g0.volume`. */
export interface DiskDirectory {
  list(): Iterable<string> | AsyncIterable<string>;
  /** `null` when there is no such file and `create` is false. */
  open(name: string, create: boolean): Promise<PersistentOverlayStorage | null>;
  remove(name: string): Promise<void>;
  /**
   * Whether `file`, one that this directory opened, could become `bytes`
   * longer. It is as long as before when the answer comes.
   */
  hasRoom(file: PersistentOverlayStorage, bytes: number): boolean | Promise<boolean>;
  /** Make the names of the files durable, where the platform can. */
  flushNames?(): void;
}

/** How a {@link DiskDirectory} answers. Each call is a kernel entry of its own. */
export interface DiskKernel {
  name(request: number, name: string): Promise<number>;
  /** A handle, 0, or a negated errno. */
  reply(request: number, answer: number): Promise<number>;
}

/** Open files that the kernel names by number. */
export class OpenFiles {
  readonly #files = new Map<number, PersistentOverlayStorage>();
  #last = 0;
  /** What went wrong last. The kernel only learns its errno. */
  failure: unknown;

  add(file: PersistentOverlayStorage): number {
    this.#files.set(++this.#last, file);
    return this.#last;
  }

  get(handle: number): PersistentOverlayStorage {
    const file = this.#files.get(handle);
    if (file === undefined) throw Object.assign(new Error("EBADF: no such open file"), { code: "EBADF" });
    return file;
  }

  /** Forget a file without closing it. */
  release(handle: number): PersistentOverlayStorage {
    const file = this.get(handle);
    this.#files.delete(handle);
    return file;
  }
}

export class DiskFiles {
  constructor(
    private readonly files: OpenFiles,
    private readonly directory: DiskDirectory,
    private readonly kernel: DiskKernel,
    private readonly errno: (error: unknown) => number,
  ) {}

  /** Answer `request` with what `run` gives, on a later turn. */
  private ask(request: number, run: () => number | Promise<number>): void {
    void Promise.resolve().then(run).catch((error: unknown) => {
      this.files.failure = error;
      return this.errno(error);
    }).then((answer) => this.kernel.reply(request, answer)).then((status) => {
      if (status < 0) console.error(`The kernel did not take the answer to disk request ${request} (errno ${-status})`);
    }).catch((error: unknown) => console.error("A disk request could not be answered", error));
  }

  open(request: number, name: string, create: boolean): void {
    this.ask(request, async () => {
      const file = await this.directory.open(name, create);
      if (file === null) return -ERRNO.ENOENT;
      return this.files.add(file);
    });
  }

  remove(request: number, name: string): void {
    this.ask(request, async () => {
      await this.directory.remove(name);
      return 0;
    });
  }

  list(request: number): void {
    this.ask(request, async () => {
      for await (const name of this.directory.list()) {
        const status = await this.kernel.name(request, name);
        if (status < 0) return status;
      }
      return 0;
    });
  }

  room(request: number, handle: number, bytes: bigint): void {
    this.ask(request, async () =>
      await this.directory.hasRoom(this.files.get(handle), Number(bytes)) ? 0 : -ERRNO.ENOSPC);
  }

  flushNames(): void {
    this.directory.flushNames?.();
  }
}
