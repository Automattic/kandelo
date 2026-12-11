/**
 * The scratch store the kernel keeps resolved deferred resources in.
 *
 * The kernel decides the layout (`runtime-core::resolved`): which bytes of
 * which resource live where, when an extent grows or moves, and when bytes
 * become readable. The host only provides positioned storage, through the
 * `host_resolved_store_read`/`_write` imports, and discards the store with its
 * transport. It is a disposable cache, not guest data: it is never synced and
 * cannot replace an unavailable resource after a reboot.
 */

/** Largest single storage call; OPFS uses one bounce buffer of this size. */
export const MAX_RESOLVED_STORE_IO_BYTES = 64 * 1024;

export interface ResolvedStore {
  /** Fill `destination` from `offset`; return the count (0 past the end). */
  readAt(offset: number, destination: Uint8Array): number;
  /** Write `source` at `offset`; return the count. */
  writeAt(offset: number, source: Uint8Array): number;
  close(): void | Promise<void>;
}

const PAGE_BYTES = 1024 * 1024;

/**
 * A store in this worker's memory, for hosts with no scratch file: no OPFS
 * scratch directory, no Node session directory. Pages are allocated as the
 * kernel writes them, so a sparse layout costs only what it holds.
 */
export function memoryResolvedStore(): ResolvedStore {
  const pages: (Uint8Array | undefined)[] = [];
  let end = 0;
  let closed = false;
  const live = () => {
    if (closed) throw Object.assign(new Error("Resolved store is closed"), { code: "EBADF" });
  };
  return {
    readAt(offset, destination) {
      live();
      const count = Math.max(0, Math.min(destination.byteLength, end - offset));
      for (let done = 0; done < count;) {
        const at = offset + done;
        const page = pages[Math.floor(at / PAGE_BYTES)];
        const start = at % PAGE_BYTES;
        const length = Math.min(count - done, PAGE_BYTES - start);
        if (page === undefined) destination.fill(0, done, done + length);
        else destination.set(page.subarray(start, start + length), done);
        done += length;
      }
      return count;
    },
    writeAt(offset, source) {
      live();
      for (let done = 0; done < source.byteLength;) {
        const at = offset + done;
        const index = Math.floor(at / PAGE_BYTES);
        const page = pages[index] ??= new Uint8Array(PAGE_BYTES);
        const start = at % PAGE_BYTES;
        const length = Math.min(source.byteLength - done, PAGE_BYTES - start);
        page.set(source.subarray(done, done + length), start);
        done += length;
      }
      end = Math.max(end, offset + source.byteLength);
      return source.byteLength;
    },
    close() {
      closed = true;
      pages.length = 0;
    },
  };
}
