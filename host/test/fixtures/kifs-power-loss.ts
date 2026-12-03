import type { PersistentOverlayStorage } from "../../src/vfs/overlay-storage";

export type StorageEvent =
  | { kind: "create" | "flush" | "remove"; file: string }
  | { kind: "truncate"; file: string; length: number }
  | { kind: "write"; file: string; offset: number; bytes: Uint8Array }
  | { kind: "directory-flush" }
  | { kind: "ack"; phase: "write" | "sync" };

type Mutation = Extract<StorageEvent, { kind: "write" | "truncate" }>;
type PendingWrite = Extract<Mutation, { kind: "write" }>;
export type DiskImage = Map<string, Uint8Array>;

export function recordStorage(
  storage: PersistentOverlayStorage, file: string, trace: StorageEvent[],
): PersistentOverlayStorage {
  return {
    len: () => storage.len(),
    readExactAt: (offset, bytes) => storage.readExactAt(offset, bytes),
    close: () => storage.close(),
    writeAllAt(offset, bytes) {
      storage.writeAllAt(offset, bytes);
      trace.push({ kind: "write", file, offset: Number(offset), bytes: Uint8Array.from(bytes) });
    },
    truncate(length) {
      storage.truncate(length);
      trace.push({ kind: "truncate", file, length: Number(length) });
    },
    flush() {
      storage.flush();
      trace.push({ kind: "flush", file });
    },
  };
}

function apply(previous: Uint8Array, mutation: Mutation): Uint8Array {
  if (mutation.kind === "write" && mutation.bytes.length === 0) return previous;
  const size = mutation.kind === "truncate" ? mutation.length
    : Math.max(previous.length, mutation.offset + mutation.bytes.length);
  const bytes = new Uint8Array(size);
  bytes.set(previous.subarray(0, size));
  if (mutation.kind === "write") bytes.set(mutation.bytes, mutation.offset);
  return bytes;
}

export type UnflushedWrites = "discard" | "complete" | "last-write" | "torn-prefix" | "torn-suffix";
type WriteEffect = "discard" | "complete" | "torn-prefix" | "torn-suffix";

function applyUnflushed(previous: Uint8Array, write: PendingWrite, effect: WriteEffect): Uint8Array {
  if (effect === "discard") return previous;
  if (effect === "complete") return apply(previous, write);
  const split = Math.min(73, write.bytes.length - 1);
  if (split <= 0) throw new Error("torn-write model needs at least two bytes");
  const suffix = effect === "torn-suffix";
  return apply(previous, {
    ...write,
    offset: write.offset + (suffix ? split : 0),
    bytes: suffix ? write.bytes.subarray(split) : write.bytes.subarray(0, split),
  });
}

/** Replay completed calls and select what reaches stable storage during the cut.
 * File flushes preserve earlier changes to that open file. Explicit directory
 * flushes preserve names, including unlinks. Other hosts may have no directory
 * flush, in which case ordered directory durability is part of the model.
 */
export function replayPowerCut(
  initial: DiskImage, completed: readonly StorageEvent[],
  volatile: UnflushedWrites | ((write: PendingWrite) => WriteEffect),
  modelDirectoryFlushes = false,
): DiskImage {
  const live = new Map([...initial].map(([name, bytes]) => [name, { bytes, stable: bytes }]));
  let stableDirectory = new Map(live);
  let pending: Mutation[] = [];
  for (const event of completed) {
    switch (event.kind) {
      case "create": {
        if (live.has(event.file)) throw new Error(`trace created existing file ${event.file}`);
        const bytes = new Uint8Array();
        const file = { bytes, stable: bytes };
        live.set(event.file, file);
        if (!modelDirectoryFlushes) stableDirectory.set(event.file, file);
        break;
      }
      case "remove":
        live.delete(event.file);
        if (!modelDirectoryFlushes) stableDirectory.delete(event.file);
        pending = pending.filter(write => write.file !== event.file);
        break;
      case "write":
      case "truncate": {
        const file = live.get(event.file);
        if (!file) throw new Error(`trace mutated absent file ${event.file}`);
        file.bytes = apply(file.bytes, event);
        pending.push(event);
        break;
      }
      case "flush": {
        const file = live.get(event.file);
        if (!file) throw new Error(`trace flushed absent file ${event.file}`);
        file.stable = file.bytes;
        pending = pending.filter(write => write.file !== event.file);
        break;
      }
      case "directory-flush":
        stableDirectory = new Map(live);
        break;
      case "ack":
        break;
    }
  }
  if (volatile === "complete") return new Map([...live].map(([name, file]) => [name, file.bytes]));

  if (typeof volatile === "function") {
    // 2026-11-28: Select effects independently when a hypothetical ordering
    // leaves multiple writes behind the same unacknowledged barrier.
    for (const write of pending) {
      if (write.kind !== "write") continue;
      const file = live.get(write.file)!;
      file.stable = applyUnflushed(file.stable, write, volatile(write));
    }
  } else if (volatile !== "discard") {
    const last = pending.findLast(write => write.kind === "write");
    if (last?.kind !== "write") throw new Error(`no unflushed write for ${volatile}`);
    const file = live.get(last.file)!;
    file.stable = applyUnflushed(file.stable, last, volatile === "last-write" ? "complete" : volatile);
  }
  return new Map([...stableDirectory].map(([name, file]) => [name, file.stable]));
}
