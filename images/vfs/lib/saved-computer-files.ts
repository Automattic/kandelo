import { type DiskDirectory, DiskFiles, type DiskKernel, OpenFiles } from "../../../host/src/vfs/disk-files";
import { positionedFailure } from "./positioned-image-targets";

/** The files that the image module reads to check a saved computer. */
export class SavedComputerFiles {
  readonly #open = new OpenFiles();
  #files: DiskFiles | null = null;

  constructor(private readonly memory: () => WebAssembly.Memory | undefined) {}

  attach(directory: Pick<DiskDirectory, "list" | "open">, module: DiskKernel): void {
    const readOnly = async () => { throw Object.assign(new Error("The check does not write"), { code: "EROFS" }); };
    this.#files = new DiskFiles(this.#open, { ...directory, remove: readOnly }, module, positionedFailure);
  }

  /** Why the module could not read, when the host could not. */
  get failure(): unknown {
    return this.#open.failure;
  }

  detach(): void {
    this.#files = null;
  }

  #bytes(pointer: number, length: number): Uint8Array {
    const memory = this.memory();
    if (memory === undefined || (pointer >>> 0) + (length >>> 0) > memory.buffer.byteLength) {
      throw Object.assign(new Error("Invalid saved computer byte window"), { code: "EFAULT" });
    }
    return new Uint8Array(memory.buffer, pointer >>> 0, length >>> 0);
  }

  #failed(error: unknown): number {
    this.#open.failure = error;
    return positionedFailure(error);
  }

  readonly imports = {
    host_disk_open: (request: number, pointer: number, length: number, create: number): void => {
      this.#files!.open(request, new TextDecoder().decode(this.#bytes(pointer, length)), create !== 0);
    },
    host_disk_list: (request: number): void => { this.#files!.list(request); },
    host_disk_len: (handle: number): bigint => {
      try { return BigInt(this.#open.get(handle).len()); }
      catch (error) { return BigInt(this.#failed(error)); }
    },
    host_disk_read: (handle: number, offset: bigint, pointer: number, length: number): number => {
      try { this.#open.get(handle).readExactAt(offset, this.#bytes(pointer, length)); return 0; }
      catch (error) { return this.#failed(error); }
    },
    host_disk_close: (handle: number): void => { this.#open.release(handle).close(); },
  };
}

export const SAVED_COMPUTER_IMPORTS = ["host_disk_open", "host_disk_list", "host_disk_len", "host_disk_read", "host_disk_close"];
