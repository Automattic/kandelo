import * as fs from "node:fs";
import { basename, dirname, join } from "node:path";
import type { StorageCloseLedger } from "../../../src/storage-close-ledger";
import { translateOpenFlags } from "./host-directories";
import type { DiskDirectory } from "../../../src/vfs/disk-files";
import { OverlayStorageFile, type OverlayStorageBackend } from "../../../src/vfs/overlay-storage";

/**
 * Files of one native directory, by name, as backing for storage the kernel
 * owns. Guests never see them.
 */
export function nodeStorage(directory: string): OverlayStorageBackend & { flushDirectory(): void } {
  return {
    open(name, flags, mode) {
      if (name === "" || name === "." || name === ".." || name !== basename(name) || name.includes("\0")) {
        throw Object.assign(new Error("Persistent backing storage requires one file name"), { code: "EINVAL" });
      }
      return fs.openSync(join(directory, name), translateOpenFlags(flags), mode);
    },
    close(handle) {
      fs.closeSync(handle);
      return 0;
    },
    read: (handle, bytes, position, length) => fs.readSync(handle, bytes, 0, length, position),
    write: (handle, bytes, position, length) => fs.writeSync(handle, bytes, 0, length, position),
    fstat: handle => fs.fstatSync(handle),
    ftruncate: (handle, length) => fs.ftruncateSync(handle, length),
    fsync: handle => fs.fsyncSync(handle),
    /** Flush the directory's own entries, on Linux or macOS. */
    flushDirectory() {
      const handle = fs.openSync(directory, fs.constants.O_RDONLY | fs.constants.O_DIRECTORY);
      try { fs.fsyncSync(handle); }
      finally { fs.closeSync(handle); }
    },
  };
}

export function openNodeOverlayStorage(
  directory: string,
  name: string,
  create: boolean,
  ledger?: StorageCloseLedger,
): OverlayStorageFile {
  return OverlayStorageFile.open(nodeStorage(directory), name, create, true, ledger);
}

/**
 * The files of the saved computer at `path`: `path.<name>`. Before KIFS v3, a
 * computer's first journal was `path` itself. The kernel gets the name
 * `journal` for it, to refuse such a computer.
 */
export function nodeDiskDirectory(path: string, ledger?: StorageCloseLedger): DiskDirectory {
  const directory = dirname(path);
  const file = (name: string) => `${basename(path)}.${name}`;
  return {
    *list() {
      if (fs.existsSync(path)) yield "journal";
      const prefix = `${basename(path)}.`;
      for (const name of fs.readdirSync(directory)) {
        if (name.startsWith(prefix)) yield name.slice(prefix.length);
      }
    },
    async open(name, create) {
      if (!create && !fs.existsSync(join(directory, file(name)))) return null;
      return openNodeOverlayStorage(directory, file(name), create, ledger);
    },
    async remove(name) {
      fs.rmSync(join(directory, file(name)), { force: true });
    },
    hasRoom(_file, bytes) {
      const { bavail, bsize } = fs.statfsSync(directory);
      return bavail * bsize >= bytes;
    },
    flushNames: process.platform === "linux" || process.platform === "darwin"
      ? () => nodeStorage(directory).flushDirectory() : undefined,
  };
}
