import * as fs from "node:fs";
import { basename, join } from "node:path";
import type { StorageCloseLedger } from "../storage-close-ledger";
import { translateOpenFlags } from "./host-fs";
import { OverlayStorageFile, type OverlayStorageBackend } from "./overlay-storage";

// 2026-11-28: These files are private byte backing for a kernel-owned volume.
// They have no guest metadata overlay to update after a write.
const backing: OverlayStorageBackend = {
  open: (path, flags, mode) => fs.openSync(path, translateOpenFlags(flags), mode),
  close(handle) {
    fs.closeSync(handle);
    return 0;
  },
  read: (handle, bytes, position, length) => fs.readSync(handle, bytes, 0, length, position),
  write: (handle, bytes, position, length) => fs.writeSync(handle, bytes, 0, length, position),
  fstat: handle => fs.fstatSync(handle),
  ftruncate: (handle, length) => fs.ftruncateSync(handle, length),
  fsync: handle => fs.fsyncSync(handle),
};

export function openNodeOverlayStorage(
  directory: string,
  name: string,
  create: boolean,
  ledger?: StorageCloseLedger,
): OverlayStorageFile {
  if (name === "" || name === "." || name === ".." || name !== basename(name) || name.includes("\0")) {
    throw Object.assign(new Error("Persistent backing storage requires one file name"), { code: "EINVAL" });
  }
  const path = join(fs.realpathSync(directory), name);
  return OverlayStorageFile.open(backing, path, create, true, ledger);
}
