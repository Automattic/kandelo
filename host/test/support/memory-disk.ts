import type { DiskDirectory } from "../../src/vfs/disk-files";
import type { PersistentOverlayStorage } from "../../src/vfs/overlay-storage";
import type { CentralizedKernelWorker } from "../../src/kernel-worker";

class MemoryFile implements PersistentOverlayStorage {
  #bytes = new Uint8Array();

  len(): number { return this.#bytes.length; }
  readExactAt(offset: number | bigint, destination: Uint8Array): void {
    const start = Number(offset);
    if (start + destination.length > this.#bytes.length) throw Object.assign(new Error("EIO: past the end"), { code: "EIO" });
    destination.set(this.#bytes.subarray(start, start + destination.length));
  }
  writeAllAt(offset: number | bigint, source: Uint8Array): void {
    const start = Number(offset);
    if (start + source.length > this.#bytes.length) this.truncate(start + source.length);
    this.#bytes.set(source, start);
  }
  truncate(length: number | bigint): void {
    const bytes = new Uint8Array(Number(length));
    bytes.set(this.#bytes.subarray(0, bytes.length));
    this.#bytes = bytes;
  }
  flush(): void {}
  close(): void {}
}

/**
 * Open a computer whose first journal is `journal` and whose other files are in
 * memory. The kernel may open the journal more than once; the caller closes it.
 */
export async function openMemoryComputer(
  worker: CentralizedKernelWorker, journal: PersistentOverlayStorage, resizable = true,
): Promise<void> {
  const files = new Map<string, PersistentOverlayStorage>([["journal", {
    len: () => journal.len(),
    readExactAt: (offset, destination) => journal.readExactAt(offset, destination),
    writeAllAt: (offset, source) => journal.writeAllAt(offset, source),
    flush: () => journal.flush(),
    truncate: (length) => journal.truncate(length),
    close() {},
  }]]);
  const directory: DiskDirectory = {
    list: () => files.keys(),
    async open(name, create) {
      if (create && !files.has(name)) files.set(name, new MemoryFile());
      return files.get(name) ?? null;
    },
    async remove(name) { files.delete(name); },
  };
  await worker.openSavedComputer(directory, { resizable, report: () => {} });
}
