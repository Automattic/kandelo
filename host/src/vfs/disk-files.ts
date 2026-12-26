/**
 * The files of one saved computer, for the kernel to use by number.
 *
 * Which file is the disk, and in what order files change, is the kernel's
 * (`runtime-core::saved_computer`). Opening, removing and listing files is
 * asynchronous in a browser, so the kernel gets those answers later.
 */
import { ERRNO } from "../generated/abi";
import type { PersistentOverlayStorage } from "./overlay-storage";

/** A saved computer's files, by names relative to it, such as `g0.volume`. */
export interface DiskDirectory {
  list(): Iterable<string> | AsyncIterable<string>;
  /** `null` when there is no such file and `create` is false. */
  open(name: string, create: boolean): Promise<PersistentOverlayStorage | null>;
  remove(name: string): Promise<void>;
  /** Make the names of the files durable, where the platform can. */
  flushNames?(): void;
}

/** How a {@link DiskDirectory} answers. Each call is a kernel entry of its own. */
export interface DiskKernel {
  name(request: number, name: string): Promise<number>;
  /** A handle, 0, or a negated errno. */
  reply(request: number, answer: number): Promise<number>;
}

export class DiskFiles {
  readonly #open = new Map<number, PersistentOverlayStorage>();
  #handles = 0;
  /** What went wrong last. The kernel only learns its errno. */
  failure: unknown;

  constructor(
    private readonly directory: DiskDirectory,
    private readonly kernel: DiskKernel,
    private readonly errno: (error: unknown) => number,
  ) {}

  /** Answer `request` with what `run` gives, on a later turn. */
  ask(request: number, run: () => number | Promise<number>): void {
    void Promise.resolve().then(run).catch((error: unknown) => {
      this.failure = error;
      return this.errno(error);
    }).then((answer) => this.kernel.reply(request, answer)).then((status) => {
      if (status < 0) console.error(`The kernel did not take the answer to disk request ${request} (errno ${-status})`);
    }).catch((error: unknown) => console.error("A disk request could not be answered", error));
  }

  open(request: number, name: string, create: boolean): void {
    this.ask(request, async () => {
      const file = await this.directory.open(name, create);
      if (file === null) return -ERRNO.ENOENT;
      this.#open.set(++this.#handles, file);
      return this.#handles;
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

  flushNames(): void {
    this.directory.flushNames?.();
  }

  file(handle: number): PersistentOverlayStorage {
    const file = this.#open.get(handle);
    if (file === undefined) throw Object.assign(new Error("EBADF: no such disk file"), { code: "EBADF" });
    return file;
  }

  close(handle: number): void {
    const file = this.file(handle);
    this.#open.delete(handle);
    file.close();
  }
}
