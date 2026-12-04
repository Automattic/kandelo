// SPDX-License-Identifier: GPL-2.0-or-later

import type { Fs, FsAttr, FsDirEntry, FsFile, FsOpenFlags, FsSetAttr, FsStatFs } from "unkernel/node";
import { ERRNO } from "../generated/abi";
import {
  Frame, MAX_DATA_BYTES, type ProtocolReader, decodeText, encodeText, LinuxRunError,
} from "./protocol";

export const AgentOp = {
  STAT: 1, OPEN: 2, CREATE: 3, READ: 4, WRITE: 5, CLOSE: 6,
  DIR_OPEN: 7, DIR_NEXT: 8, READLINK: 9, MKDIR: 10, REMOVE: 11,
  RENAME: 12, SYMLINK: 13, LINK: 14, SETATTR: 15, FSTAT: 16, FSETATTR: 17,
  FSYNC: 18, STATFS: 19,
  NET_OPEN: 20, NET_CONNECTED: 21, NET_WRITE: 22, NET_READ: 23, NET_SHUTDOWN: 24,
  DISK_OPEN: 25, DISK_PUBLISH: 26,
} as const;
export const AgentOpen = { READ: 1, WRITE: 2, TRUNCATE: 4, APPEND: 8 } as const;
export const AgentAttr = { MODE: 1, UID: 2, GID: 4, SIZE: 8, ATIME: 16, MTIME: 32 } as const;
const CHUNK_BYTES = MAX_DATA_BYTES - 20;
const MAX_PENDING = 64;
const errnoNames = new Map<number, string>(Object.entries(ERRNO).map(([name, value]) => [value, name]));

function fsError(code: string): Error {
  return Object.assign(new Error("Kandelo file agent: " + code), { code });
}

/** One ordered request at a time, over the agent's authenticated guest TCP connection. */
export class FileAgent {
  private tail = Promise.resolve();
  private waiting?: PromiseWithResolvers<Uint8Array>;
  private pending = 0;
  private closed = false;
  private readonly finished = Promise.withResolvers<void>();
  readonly exited = this.finished.promise;

  constructor(
    readonly uid: number, readonly gid: number, readonly home: string, readonly shares: readonly string[],
    private readonly input: ProtocolReader, private readonly send: (type: number, bytes: Uint8Array) => Promise<void>,
    private readonly disconnect: () => void,
  ) {}

  async run(): Promise<void> {
    try {
      for (let frame = await this.input.frame(); frame; frame = await this.input.frame()) {
        const waiting = this.waiting;
        if (!waiting || frame.type !== Frame.AGENT_REPLY || frame.payload.byteLength < 4) {
          throw new LinuxRunError(71, "unexpected response from the Kandelo file agent");
        }
        this.waiting = undefined;
        const errno = view(frame.payload).getUint32(0, true);
        if (errno === 0) waiting.resolve(frame.payload.subarray(4));
        else waiting.reject(fsError(errnoNames.get(errno) ?? "EIO"));
      }
    } finally {
      this.close();
    }
  }

  get isOpen(): boolean { return !this.closed; }

  close(): void {
    if (this.closed) return;
    this.closed = true;
    this.waiting?.reject(fsError("EIO"));
    this.waiting = undefined;
    this.disconnect();
    this.finished.resolve();
  }

  async request(op: number, ...parts: Uint8Array[]): Promise<Uint8Array> {
    if (this.closed) throw fsError("EIO");
    if (this.pending >= MAX_PENDING) throw fsError("EBUSY");
    const length = 1 + parts.reduce((sum, part) => sum + part.length, 0);
    if (length > MAX_DATA_BYTES) throw fsError("E2BIG");
    const bytes = new Uint8Array(length);
    bytes[0] = op;
    let offset = 1;
    for (const part of parts) {
      bytes.set(part, offset);
      offset += part.length;
    }

    this.pending++;
    const result = this.tail.then(async () => {
      if (this.closed) throw fsError("EIO");
      const reply = Promise.withResolvers<Uint8Array>();
      this.waiting = reply;
      const [, response] = await Promise.all([
        this.send(Frame.AGENT_REQUEST, bytes),
        reply.promise,
      ]).catch((error) => {
        if (this.waiting === reply) this.close();
        throw error;
      });
      return response;
    });
    this.tail = result.then(() => {}, () => {});
    try { return await result; } finally { this.pending--; }
  }
}

function view(bytes: Uint8Array) {
  return new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
}

function u32(value: number): Uint8Array {
  const bytes = new Uint8Array(4);
  view(bytes).setUint32(0, value, true);
  return bytes;
}

function u64(value: number): Uint8Array {
  const bytes = new Uint8Array(8);
  view(bytes).setBigUint64(0, BigInt(value), true);
  return bytes;
}

function string(value: string): Uint8Array {
  if (!value || value.includes("\0")) throw fsError("EINVAL");
  const text = encodeText(value);
  if (text.length >= 4096) throw fsError("ENAMETOOLONG");
  const bytes = new Uint8Array(text.length + 4);
  view(bytes).setUint32(0, text.length, true);
  bytes.set(text, 4);
  return bytes;
}

function fileType(mode: number): FsDirEntry["type"] {
  switch (mode & 0o170000) {
    case 0o040000: return "dir";
    case 0o120000: return "symlink";
    case 0o100000: return "file";
    default: throw fsError("EOPNOTSUPP");
  }
}

export function absolutePath(path: string): boolean {
  return path.startsWith("/") && !path.includes("\0")
    && (path === "/" || path.slice(1).split("/").every((part) => part !== "" && part !== "." && part !== ".."));
}

function fileAttributes(agent: FileAgent, bytes: Uint8Array): FsAttr {
  const linuxOwner = agent.uid === 0 ? 0 : 1000;
  if (bytes.length !== 64) throw fsError("EIO");
  const out = view(bytes);
  const mode = out.getUint32(0, true);
  const uid = out.getUint32(4, true);
  const gid = out.getUint32(8, true);
  return {
    type: fileType(mode), mode: mode & 0o7777,
    uid: uid === agent.uid ? linuxOwner : uid,
    gid: gid === agent.gid ? linuxOwner : gid,
    nlink: out.getUint32(12, true),
    size: Number(out.getBigUint64(16, true)),
    ino: out.getBigUint64(24, true),
    dev: out.getBigUint64(32, true),
    atimeMs: Number(out.getBigInt64(40, true)),
    mtimeMs: Number(out.getBigInt64(48, true)),
    ctimeMs: Number(out.getBigInt64(56, true)),
    version: 0,
  };
}

function encodeAttributes(agent: FileAgent, attr: FsSetAttr): Uint8Array {
  const linuxOwner = agent.uid === 0 ? 0 : 1000;
  const bytes = new Uint8Array(40);
  const target = view(bytes);
  let mask = 0;
  if (attr.mode !== undefined) { mask |= AgentAttr.MODE; target.setUint32(4, attr.mode, true); }
  if (attr.uid !== undefined) {
    mask |= AgentAttr.UID;
    target.setUint32(8, attr.uid === linuxOwner ? agent.uid : attr.uid, true);
  }
  if (attr.gid !== undefined) {
    mask |= AgentAttr.GID;
    target.setUint32(12, attr.gid === linuxOwner ? agent.gid : attr.gid, true);
  }
  if (attr.size !== undefined) { mask |= AgentAttr.SIZE; target.setBigUint64(16, BigInt(attr.size), true); }
  if (attr.atimeMs !== undefined) { mask |= AgentAttr.ATIME; target.setBigInt64(24, BigInt(Math.trunc(attr.atimeMs)), true); }
  if (attr.mtimeMs !== undefined) { mask |= AgentAttr.MTIME; target.setBigInt64(32, BigInt(Math.trunc(attr.mtimeMs)), true); }
  target.setUint32(0, mask, true);
  return bytes;
}

function fileHandle(agent: FileAgent, handle: Uint8Array, writable: boolean): FsFile {
  let closed = false;
  return {
    async read(offset, length) {
      const result = new Uint8Array(Math.min(length, 1024 * 1024));
      let count = 0;
      while (count < result.length) {
        const size = Math.min(result.length - count, CHUNK_BYTES);
        const bytes = await agent.request(AgentOp.READ, handle, u64(offset + count), u32(size));
        if (bytes.length > size) throw fsError("EIO");
        result.set(bytes, count);
        count += bytes.length;
        if (bytes.length < size) break;
      }
      return result.subarray(0, count);
    },
    write: writable ? async (offset, data) => {
      let count = 0;
      while (count < data.length) {
        const chunk = data.subarray(count, count + CHUNK_BYTES);
        let wrote: number;
        try {
          wrote = view(await agent.request(AgentOp.WRITE, handle, u64(offset + count), u32(chunk.length), chunk))
            .getUint32(0, true);
        } catch (error) {
          if (count) return count;
          throw error;
        }
        if (wrote > chunk.length) throw fsError("EIO");
        count += wrote;
        if (wrote < chunk.length) break;
      }
      return count;
    } : undefined,
    getattr: async () => fileAttributes(agent, await agent.request(AgentOp.FSTAT, handle)),
    setattr: async (value) => { await agent.request(AgentOp.FSETATTR, handle, encodeAttributes(agent, value)); },
    fsync: async () => { await agent.request(AgentOp.FSYNC, handle); },
    close: async () => {
      if (closed) return;
      closed = true;
      await agent.request(AgentOp.CLOSE, handle);
    },
  };
}

export interface AgentDiskFile {
  file: FsFile;
  fresh: boolean;
  publish(): Promise<void>;
}

export async function openAgentDisk(agent: FileAgent): Promise<AgentDiskFile> {
  const reply = await agent.request(AgentOp.DISK_OPEN);
  if (reply.length !== 5 || reply[4] > 1) throw fsError("EIO");
  return {
    file: fileHandle(agent, reply.subarray(0, 4), true),
    fresh: reply[4] === 1,
    async publish() { await agent.request(AgentOp.DISK_PUBLISH); },
  };
}

/** Each mount resolves inside Kandelo, using only the agent's ordinary POSIX credentials. */
export function kandeloFiles(agent: FileAgent, root: string): Fs {
  const pathTo = (path: string) => {
    if (!absolutePath(path)) throw fsError("EINVAL");
    return string(root === "/" ? path : path === "/" ? root : root + path);
  };

  const openFile = async (op: number, path: string, flags: number, writable: boolean): Promise<FsFile> =>
    fileHandle(agent, await agent.request(op, pathTo(path), u32(flags)), writable);

  return {
    getattr: async (path) => fileAttributes(agent, await agent.request(AgentOp.STAT, pathTo(path))),
    async readdir(path) {
      const handle = await agent.request(AgentOp.DIR_OPEN, pathTo(path));
      const entries: FsDirEntry[] = [];
      try {
        for (;;) {
          const batch = await agent.request(AgentOp.DIR_NEXT, handle);
          if (!batch.length) return entries;
          const sizes = view(batch);
          for (let pos = 0; pos < batch.length;) {
            const length = sizes.getUint32(pos, true);
            pos += 4;
            if (length < 21 || pos + length > batch.length) throw fsError("EIO");
            const entry = view(batch.subarray(pos, pos + length));
            entries.push({
              name: decodeText(batch.subarray(pos + 20, pos + length)),
              type: fileType(entry.getUint32(0, true)),
              ino: entry.getBigUint64(4, true),
              dev: entry.getBigUint64(12, true),
            });
            pos += length;
          }
        }
      } finally { await agent.request(AgentOp.CLOSE, handle).catch(() => {}); }
    },
    open: (path, flags: FsOpenFlags) => openFile(AgentOp.OPEN, path,
      (flags.read ? AgentOpen.READ : 0) | (flags.write ? AgentOpen.WRITE : 0) |
      (flags.truncate ? AgentOpen.TRUNCATE : 0) | (flags.append ? AgentOpen.APPEND : 0), flags.write),
    create: (path, mode) => openFile(AgentOp.CREATE, path, mode, true),
    mkdir: async (path, mode) => { await agent.request(AgentOp.MKDIR, pathTo(path), u32(mode)); },
    symlink: async (path, target) => { await agent.request(AgentOp.SYMLINK, pathTo(path), string(target)); },
    readlink: async (path) => decodeText(await agent.request(AgentOp.READLINK, pathTo(path))),
    remove: async (path, dir) => { await agent.request(AgentOp.REMOVE, pathTo(path), u32(Number(dir))); },
    rename: async (from, to) => { await agent.request(AgentOp.RENAME, pathTo(from), pathTo(to)); },
    link: async (target, path) => { await agent.request(AgentOp.LINK, pathTo(target), pathTo(path)); },
    setattr: async (path, value) => { await agent.request(AgentOp.SETATTR, pathTo(path), encodeAttributes(agent, value)); },
    async statfs(): Promise<FsStatFs> {
      const out = view(await agent.request(AgentOp.STATFS, pathTo("/")));
      return {
        bsize: out.getUint32(0, true),
        blocks: Number(out.getBigUint64(4, true)),
        bfree: Number(out.getBigUint64(12, true)),
        bavail: Number(out.getBigUint64(20, true)),
        files: Number(out.getBigUint64(28, true)),
        ffree: Number(out.getBigUint64(36, true)),
        namelen: out.getUint32(44, true),
      };
    },
  };
}
