import { browserPersistenceDirectory } from "../../../../../host/src/browser-computer-storage";
import type { DiskDirectory } from "../../../../../host/src/vfs/disk-files";
import { opfsDiskDirectory } from "../../../../../host/src/vfs/overlay-storage";

/** Workers have it, and this project's library types do not. */
declare class FileReaderSync {
  readAsArrayBuffer(blob: Blob): ArrayBuffer;
}

/**
 * The files of a saved computer as they are now, for reading in a Worker. An
 * access handle would need the computer's lease, which another page may have.
 */
export function savedComputerSnapshots(name: string): Pick<DiskDirectory, "list" | "open"> {
  return {
    list: () => opfsDiskDirectory(name).list(),
    async open(entry) {
      let file: File;
      try {
        file = await (await (await browserPersistenceDirectory(name)).getFileHandle(`${name}.${entry}`)).getFile();
      } catch (error) {
        if (error instanceof DOMException && error.name === "NotFoundError") return null;
        throw error;
      }
      const refuse = () => { throw Object.assign(new Error("EROFS: a snapshot"), { code: "EROFS" }); };
      return {
        len: () => file.size,
        readExactAt(offset, destination) {
          const start = Number(offset);
          const bytes = new Uint8Array(new FileReaderSync().readAsArrayBuffer(file.slice(start, start + destination.length)));
          if (bytes.length !== destination.length) throw Object.assign(new Error("EIO: past the end"), { code: "EIO" });
          destination.set(bytes);
        },
        writeAllAt: refuse, truncate: refuse, flush: refuse, close() {},
      };
    },
  };
}
