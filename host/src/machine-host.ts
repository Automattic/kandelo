import {
  encodeMachineRequest, isAbsent, MACHINE_REQUEST, MachineRequestError, readDescription, readFileAnswer, readListing,
  type MachineAnswerMessage, type MachineRequestMessage,
} from "./machine-request";
import { ERRNO, FILE_MODES } from "./generated/abi";
import { assertVfsFileRange } from "./vfs/file-range";
import type { VfsDirEntrySnapshot, VfsPathStat } from "./vfs/vfs";

export interface VfsFileSnapshot {
  data: Uint8Array;
  mode: number;
}

/** What `NodeKernelHost` and `BrowserKernel` have in common. */
export abstract class MachineHost<ToWorker extends { type: string }> {
  protected initialized = false;
  protected workerStarted = false;
  protected shuttingDown = false;
  protected kernelFatalError: Error | null = null;
  protected nextRequestId = 1;
  protected readonly pendingRequests = new Map<number, { resolve: (val: any) => void; reject: (err: Error) => void }>();
  /** How many bytes a read of a whole file may give. */
  protected maxVfsFileReadBytes = 0;
  /** The answers of which more is to come. */
  readonly #pieces = new Map<number, Uint8Array[]>();

  protected abstract sendToWorker(message: ToWorker | MachineRequestMessage, transfer?: readonly unknown[]): void;

  protected request(requestId: number, message: ToWorker | MachineRequestMessage, transfer?: readonly unknown[]): Promise<any> {
    return new Promise((resolve, reject) => {
      if (this.kernelFatalError !== null) {
        reject(this.kernelFatalError);
        return;
      }
      if (!this.workerStarted || (this.shuttingDown && message.type !== "destroy")) {
        reject(new Error("kernel host is not accepting requests"));
        return;
      }
      this.pendingRequests.set(requestId, { resolve, reject });
      this.sendToWorker(message, transfer);
    });
  }

  protected takeResponse(message: { requestId: number; result: unknown; error?: string }): void {
    const pending = this.pendingRequests.get(message.requestId);
    if (pending === undefined) return;
    this.pendingRequests.delete(message.requestId);
    if (message.error) pending.reject(new Error(message.error));
    else pending.resolve(message.result);
  }

  protected takeAnswer({ requestId, pieces, end }: MachineAnswerMessage): void {
    const pending = this.pendingRequests.get(requestId);
    const all = this.#pieces.get(requestId) ?? [];
    all.push(...pieces);
    if (end === undefined && pending !== undefined) {
      this.#pieces.set(requestId, all);
      return;
    }
    this.#pieces.delete(requestId);
    this.pendingRequests.delete(requestId);
    if (end === 0) pending?.resolve(all);
    else pending?.reject(new MachineRequestError(`errno ${end}`, end!));
  }

  /** Ask the kernel about the file `path`. `what` names the request if it fails. */
  async #askAbout(what: string, kind: number, path: string, values?: readonly number[]): Promise<Uint8Array[]> {
    if (!this.initialized) throw new Error("VFS read requires an initialized kernel");
    const requestId = this.nextRequestId++;
    const message: MachineRequestMessage = {
      type: "machine_request", requestId, record: encodeMachineRequest(kind, path, values),
    };
    try {
      return await this.request(requestId, message);
    } catch (error) {
      if (!(error instanceof MachineRequestError)) throw error;
      const more = error.errno === ERRNO.EFBIG && kind === MACHINE_REQUEST.readFile
        ? `: Whole-file read exceeds its ${values![1]}-byte memory allowance; use ranged reads` : "";
      throw new MachineRequestError(`${what} failed: ${path} (errno ${error.errno})${more}`, error.errno);
    }
  }

  async #readFile(path: string, offset: number, length: number, whole: boolean) {
    try {
      return readFileAnswer(await this.#askAbout(
        "rootfs read", MACHINE_REQUEST.readFile, path, [offset, length, whole ? 1 : 0]));
    } catch (error) {
      if (isAbsent(error) || (error instanceof MachineRequestError && error.errno === ERRNO.EISDIR)) return null;
      throw error;
    }
  }

  /**
   * Read a regular file of the machine, following symlinks. `null` means that
   * no such file is there. A file that is fetched on demand is fetched first.
   */
  async readFileFromVfs(path: string): Promise<Uint8Array | null> {
    return (await this.#readFile(path, 0, this.maxVfsFileReadBytes, true))?.data ?? null;
  }

  /** `readFileFromVfs` with the file's permission bits, to restore it later. */
  async readFileSnapshotFromVfs(path: string): Promise<VfsFileSnapshot | null> {
    const file = await this.#readFile(path, 0, this.maxVfsFileReadBytes, true);
    return file && { data: file.data, mode: file.mode & FILE_MODES.S_MODE_BITS };
  }

  /** Read up to `length` bytes of a regular file from `offset` on. */
  async readFileRangeFromVfs(path: string, offset: number, length: number): Promise<Uint8Array | null> {
    assertVfsFileRange(offset, length);
    return (await this.#readFile(path, offset, length, false))?.data ?? null;
  }

  /**
   * List a directory of the machine. `null` means that it does not exist.
   * Entries are described without following a final symlink.
   */
  async readDirFromVfs(path: string): Promise<VfsDirEntrySnapshot[] | null> {
    try {
      return readListing(await this.#askAbout("rootfs listing", MACHINE_REQUEST.listDirectory, path));
    } catch (error) {
      if (isAbsent(error)) return null;
      throw error;
    }
  }

  /** Describe a file of the machine, following symlinks. `null` means that it does not exist. */
  async statVfsPath(path: string): Promise<VfsPathStat | null> {
    try {
      return readDescription(await this.#askAbout("rootfs stat", MACHINE_REQUEST.describeFile, path));
    } catch (error) {
      if (isAbsent(error)) return null;
      throw error;
    }
  }
}
