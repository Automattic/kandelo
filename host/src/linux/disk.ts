// SPDX-License-Identifier: GPL-2.0-or-later

import type { BlockDevice, FlushTracker, FsFile } from "unkernel/node";
import type { AgentDiskFile } from "./file-agent";

type DiskSdk = Pick<typeof import("unkernel/node"), "bundledBoot" | "readKwsparse" | "FlushTracker" | "F_FLUSH">;

const HEADER_BYTES = 4096;
const INDEX_PAGE_BYTES = 4096;
const EXTENT_BYTES = 16 * 1024;
const MAGIC = new TextEncoder().encode("KDLDSK01");

export class LinuxDataDisk implements BlockDevice {
  readonly persistent = true;
  private readonly table: DataView;
  private readonly used: Uint8Array;
  private readonly dataOffset: number;
  private readonly dirty = new Set<number>();
  private next = 0;
  private tail = Promise.resolve();
  private closing?: Promise<void>;

  private constructor(
    readonly size: number, private readonly file: FsFile, readonly flags: number, private readonly syncs: FlushTracker,
  ) {
    const extents = Math.ceil(size / EXTENT_BYTES);
    this.table = new DataView(new ArrayBuffer(Math.ceil(extents * 4 / INDEX_PAGE_BYTES) * INDEX_PAGE_BYTES));
    this.used = new Uint8Array(extents);
    this.dataOffset = HEADER_BYTES + this.table.byteLength;
  }

  static async open(
    source: AgentDiskFile, module: WebAssembly.Module, sdk: DiskSdk, signal: AbortSignal,
  ): Promise<LinuxDataDisk> {
    const { file, fresh } = source;
    try {
      const template = sdk.bundledBoot(module).datadisk;
      if (!template) throw new Error("The Linux kernel has no data disk template");
      const base = await sdk.readKwsparse(template);
      if (!Number.isSafeInteger(base.size) || base.size <= 0 || base.size > 16 * 1024 ** 3 ||
          base.size % EXTENT_BYTES !== 0) {
        throw new Error("Invalid Linux data disk size");
      }
      const disk = new LinuxDataDisk(base.size, file, sdk.F_FLUSH, new sdk.FlushTracker());
      const header = new Uint8Array(HEADER_BYTES);
      header.set(MAGIC);
      new DataView(header.buffer).setBigUint64(8, BigInt(base.size), true);
      signal.throwIfAborted();
      if (fresh) {
        await file.setattr!({ size: disk.dataOffset });
        await disk.writeFile(0, header);
        for (const [i, block] of base.indices.entries()) {
          signal.throwIfAborted();
          await disk.write(block * base.blockSize, [base.block(i)]);
        }
        await disk.flush();
        signal.throwIfAborted();
        await source.publish();
      } else {
        const existing = await disk.readFile(0, HEADER_BYTES);
        if (!existing.every((value, index) => value === header[index])) {
          throw new Error("Incompatible Linux data disk in the Kandelo home directory");
        }
        const length = (await file.getattr!()).size;
        if (length === undefined || length < disk.dataOffset || length > disk.dataOffset + base.size) {
          throw new Error("Invalid Linux data disk length");
        }
        await disk.loadIndex(length, signal);
      }
      return disk;
    } catch (error) {
      await Promise.resolve().then(() => file.close?.()).catch(() => {});
      throw error;
    }
  }

  get flushSeq(): number { return this.syncs.flushSeq; }
  whenFlushed(after: number): Promise<void> { return this.syncs.whenFlushed(after); }

  close(): Promise<void> {
    return this.closing ??= this.tail.then(() => this.file.close?.());
  }

  read(offset: number, views: Uint8Array[]): Promise<void> {
    return this.transfer(offset, views, async (extent, within, target) => {
      const slot = this.table.getUint32(extent * 4, true);
      if (slot) target.set(await this.readFile(this.slotOffset(slot - 1) + within, target.length));
      else target.fill(0);
    });
  }

  write(offset: number, views: Uint8Array[]): Promise<void> {
    return this.transfer(offset, views, async (extent, within, source) => {
      const slot = this.table.getUint32(extent * 4, true);
      if (slot) {
        await this.writeFile(this.slotOffset(slot - 1) + within, source);
        return;
      }
      while (this.used[this.next]) this.next++;
      if (this.next >= this.used.length) throw new Error("Kandelo Linux data disk is full");
      const blank = new Uint8Array(EXTENT_BYTES);
      blank.set(source, within);
      await this.writeFile(this.slotOffset(this.next), blank);
      this.used[this.next] = 1;
      this.table.setUint32(extent * 4, ++this.next, true);
      this.dirty.add(Math.floor(extent * 4 / INDEX_PAGE_BYTES) * INDEX_PAGE_BYTES);
    });
  }

  flush(): Promise<void> {
    const sequence = this.syncs.begin();
    return this.queue(async () => {
      // A power loss may drop unflushed extents. An indexed extent always
      // refers to data that reached Kandelo storage before the index did.
      await this.file.fsync!();
      if (this.dirty.size) {
        for (const offset of this.dirty) {
          await this.writeFile(HEADER_BYTES + offset, new Uint8Array(this.table.buffer, offset, INDEX_PAGE_BYTES));
        }
        await this.file.fsync!();
        this.dirty.clear();
      }
      this.syncs.done(sequence);
    });
  }

  private async loadIndex(length: number, signal: AbortSignal): Promise<void> {
    const bytes = new Uint8Array(this.table.buffer);
    for (let off = 0; off < bytes.length; off += 128 * 1024) {
      signal.throwIfAborted();
      const count = Math.min(128 * 1024, bytes.length - off);
      bytes.set(await this.readFile(HEADER_BYTES + off, count), off);
    }
    for (let extent = 0; extent < this.used.length; extent++) {
      const slot = this.table.getUint32(extent * 4, true);
      if (!slot) continue;
      if (slot > this.used.length || this.used[slot - 1] || this.slotOffset(slot) > length) {
        throw new Error("Invalid allocation in the Kandelo Linux data disk");
      }
      this.used[slot - 1] = 1;
    }
  }

  private slotOffset(index: number): number {
    return this.dataOffset + index * EXTENT_BYTES;
  }

  private async readFile(offset: number, length: number): Promise<Uint8Array> {
    const bytes = await this.file.read(offset, length);
    if (bytes.length !== length) throw new Error("Short read from the Kandelo Linux data disk");
    return bytes;
  }

  private async writeFile(offset: number, bytes: Uint8Array): Promise<void> {
    const count = await this.file.write!(offset, bytes);
    if (count !== bytes.length) throw new Error("Short write to the Kandelo Linux data disk");
  }

  private queue(operation: () => Promise<void>): Promise<void> {
    if (this.closing) return Promise.reject(new Error("The Kandelo Linux data disk is closed"));
    const pending = this.tail.then(operation);
    this.tail = pending.catch(() => {});
    return pending;
  }

  private transfer(
    offset: number, views: Uint8Array[],
    visit: (extent: number, within: number, bytes: Uint8Array) => Promise<void>,
  ): Promise<void> {
    const size = views.reduce((sum, bytes) => sum + bytes.length, 0);
    if (!Number.isSafeInteger(offset) || offset < 0 || offset + size > this.size) {
      return Promise.reject(new Error("Out-of-bounds access to the Kandelo Linux data disk"));
    }
    return this.queue(async () => {
      for (const view of views) {
        for (let start = 0; start < view.length;) {
          const within = offset % EXTENT_BYTES;
          const count = Math.min(EXTENT_BYTES - within, view.length - start);
          await visit(Math.floor(offset / EXTENT_BYTES), within, view.subarray(start, start + count));
          start += count;
          offset += count;
        }
      }
    });
  }
}
