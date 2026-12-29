/// <reference path="./opfs-types.d.ts" />
/** Errors with a name from `errno.h`, for a file that holds what a kernel owns. */
export function storageError(code: "EBADF" | "EIO" | "ENOSPC" | "EOVERFLOW"): Error & { code: string } {
  return Object.assign(new Error(`${code}: persistent overlay storage`), { code });
}

/** What a browser throws when its storage is full, as `ENOSPC`. */
export function opfsStorageError(error: unknown): unknown {
  // Firefox has an exception of its own, not a DOMException, for a device without space.
  const name = (error as { name?: unknown } | null)?.name;
  return name === "QuotaExceededError" || name === "NS_ERROR_FILE_NO_DEVICE_SPACE" ? storageError("ENOSPC") : error;
}

/** Write some of `source`, and return how much: at least one byte. */
export function writeOpfs(handle: Pick<FileSystemSyncAccessHandle, "write">, source: Uint8Array, at: number): number {
  let written: number;
  try {
    written = handle.write(source, { at });
  } catch (error) {
    throw opfsStorageError(error);
  }
  if (!Number.isInteger(written) || written <= 0 || written > source.byteLength) {
    // [RUNTIME-WORKAROUND: CHROMIUM-OPFS-NO-SPACE-BYTE-COUNT] 2026-11-27:
    // Chromium can return FILE_ERROR_NO_SPACE (-8) as an unsigned count.
    throw storageError(written === 0xffff_fff8 ? "ENOSPC" : "EIO");
  }
  return written;
}

/** Change a file in a way that can need space. */
export function changeOpfs(change: () => void): void {
  try {
    change();
  } catch (error) {
    throw opfsStorageError(error);
  }
}
