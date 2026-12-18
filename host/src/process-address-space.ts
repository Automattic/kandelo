import * as G from './generated/program-extensions';
import { memoryGroupAccess, publishMemoryGroupNotification, type MemoryGroupCopyOnWriteBreak } from './memory-group-notification';
import { fillMemoryBytes } from './memory-fill';

const PAGE = G.MEMORY_GROUP_PAGE_BYTES;
// PRIVATE: the access needs a frame only this image names (wait, notify);
// write rights imply it. Rust breaks copy-on-write pages for both.
const READ = 1, WRITE = 2, PRIVATE = G.MEMORY_GROUP_HOST_ACCESS_PRIVATE;

export class ProcessAddressFault extends RangeError {
  readonly reason: 'bounds' | 'protection' | 'retired' | 'metadata' | 'nomem';
  constructor(reason: ProcessAddressFault['reason']) {
    super(`Process address-space ${reason}`);
    this.reason = reason;
  }
}

export type NativeI32ObservationResult =
  | { readonly async: false; readonly value: string }
  | { readonly async: true; readonly value: Promise<string> };
const observationPromiseThen = Promise.prototype.then;

/** Disposable-kernel observer of one exact physical word. Keep that word and
 * its image pin until the engine's actual promise settles, even if the source
 * is revoked or remapped. Waking does not itself establish settlement.
 */
export class NativeI32Observation {
  private phase: 'prepared' | 'pending' | 'settled' = 'prepared';
  constructor(private word: Int32Array | undefined,
    private releasePin?: () => void) {}
  get settled(): boolean { return this.phase === 'settled'; }
  cancelUnarmed(): void {
    if (this.phase !== 'prepared') throw new Error('Native observation has already been armed');
    this.finish();
  }
  arm(expected: number, timeout?: number): NativeI32ObservationResult {
    if (this.phase !== 'prepared' || !this.word) throw new Error('Native observation cannot be armed twice');
    // If arming or continuation registration unexpectedly throws, retain the
    // target/pin for containment. No caller may infer engine cancellation.
    this.phase = 'pending';
    const result = Atomics.waitAsync(this.word, 0, expected, timeout);
    if (!result.async) { this.finish(); return result; }
    const value = Reflect.apply(observationPromiseThen, result.value, [
      (value: string) => { this.finish(); return value; },
      (cause: unknown) => { this.finish(); throw cause; },
    ]) as Promise<string>;
    return { async: true, value };
  }
  wake(): void {
    if (this.phase === 'pending' && this.word) Atomics.notify(this.word, 0);
  }
  private finish(): void {
    this.phase = 'settled'; this.word = undefined;
    const release = this.releasePin; this.releasePin = undefined; release?.();
  }
}

/** Bytes are always guest virtual addresses. Reads return independent storage;
 * neither API exposes a group backing as a pointer-addressed native buffer.
 */
export interface ProcessAddressSpace {
  readonly kind: 'linear' | 'grouped';
  readonly identity: object;
  readonly byteLength: number;
  checkAccessRange(address: number, length: number, access: 'read' | 'write'): void;
  readBytes(address: number, length: number): Uint8Array;
  writeBytes(address: number, source: Uint8Array): void;
  fillBytes(address: number, length: number, value: number): void;
  atomicLoadI32(address: number): number;
  atomicStoreI32(address: number, value: number): number;
  atomicCompareExchangeI32(address: number, expected: number, replacement: number): number;
  notifyI32(address: number, count: number): number;
  /** Preflight both ranges, copy bytes, then publish a status word and wake. */
  publishBytes(address: number, source: Uint8Array, signalAddress: number, signalValue: number, count: number): number;
}
interface Span { physical: number; length: number }

function checkNotifyCount(count: number): void {
  if (!Number.isSafeInteger(count) || count < 0 || count > 0xffffffff) {
    throw new ProcessAddressFault('bounds');
  }
}

function range(address: number, length: number, limit: number): void {
  if (!Number.isSafeInteger(address) || !Number.isSafeInteger(length)
      || address < 0 || length < 0 || address > limit || length > limit - address) {
    throw new ProcessAddressFault('bounds');
  }
}

/** Validate the original i64 import argument before narrowing it for JS views. */
export function processAddressFromWasm(address: bigint, length: number, limit: number): number {
  if (typeof address !== 'bigint' || address < 0n || address > BigInt(limit)) {
    throw new ProcessAddressFault('bounds');
  }
  const pointer = Number(address);
  range(pointer, length, limit);
  return pointer;
}
function snapshot(source: Uint8Array): Uint8Array {
  // A SharedArrayBuffer obtained before grow can alias a newer buffer object.
  // Own the source before any stores; buffer-object equality is insufficient.
  const copy = new Uint8Array(source.byteLength);
  copy.set(source);
  return copy;
}

export class LinearProcessAddressSpace implements ProcessAddressSpace {
  readonly kind = 'linear' as const;
  readonly identity: object = Object.freeze({});
  private memory: WebAssembly.Memory | undefined;
  constructor(memory: WebAssembly.Memory) { this.memory = memory; }
  private current(): WebAssembly.Memory {
    if (!this.memory) throw new ProcessAddressFault('retired');
    return this.memory;
  }
  detachHostAccess(): void { this.memory = undefined; }
  get byteLength(): number { return this.current().buffer.byteLength; }
  checkAccessRange(address: number, length: number, access: 'read' | 'write'): void {
    if (access !== 'read' && access !== 'write') throw new ProcessAddressFault('metadata');
    range(address, length, this.byteLength);
  }
  readBytes(address: number, length: number): Uint8Array {
    range(address, length, this.byteLength);
    const copy = new Uint8Array(length);
    copy.set(new Uint8Array(this.current().buffer, address, length));
    return copy;
  }
  writeBytes(address: number, source: Uint8Array): void {
    range(address, source.byteLength, this.byteLength);
    new Uint8Array(this.current().buffer, address, source.byteLength).set(source);
  }
  fillBytes(address: number, length: number, value: number): void {
    range(address, length, this.byteLength);
    fillMemoryBytes(this.current(), address, length, value);
  }
  private atomicWord(address: number): Int32Array {
    const memory = this.current();
    range(address, 4, memory.buffer.byteLength);
    if (address % 4 || !(memory.buffer instanceof SharedArrayBuffer)) {
      throw new ProcessAddressFault('bounds');
    }
    return new Int32Array(memory.buffer, address, 1);
  }
  atomicLoadI32(address: number): number { return Atomics.load(this.atomicWord(address), 0); }
  atomicStoreI32(address: number, value: number): number { return Atomics.store(this.atomicWord(address), 0, value); }
  atomicCompareExchangeI32(address: number, expected: number, replacement: number): number {
    return Atomics.compareExchange(this.atomicWord(address), 0, expected, replacement);
  }
  notifyI32(address: number, count: number): number {
    checkNotifyCount(count);
    return Atomics.notify(this.atomicWord(address), 0, count);
  }
  publishBytes(address: number, source: Uint8Array, signalAddress: number, signalValue: number, count: number): number {
    range(address, source.byteLength, this.byteLength);
    const signal = this.atomicWord(signalAddress);
    checkNotifyCount(count);
    this.writeBytes(address, source);
    Atomics.store(signal, 0, signalValue);
    return Atomics.notify(signal, 0, count);
  }
}

export interface GroupAddressSpaceBinding {
  readonly memory: WebAssembly.Memory;
  readonly root: number;
  readonly maximumPages: number;
  /** The kernel-realm owner validates exact image generation and live custody. */
  readonly assertLive: () => void;
  /** Only the kernel image owner may retain engine observers past revocation. */
  /** The kernel's copy-on-write break for this image, under its own
   * admission. Without it a write to a copy-on-write page faults. */
  readonly breakCopyOnWrite?: MemoryGroupCopyOnWriteBreak;
}

/** A virtual root, distinct from the physical Memory shared with other images.
 * Its binding is supplied only after admission/root allocation by the owning
 * Worker. This byte-access primitive does not authorize membership or page reuse.
 */
export class GroupProcessAddressSpace implements ProcessAddressSpace {
  readonly kind = 'grouped' as const;
  readonly identity: object = Object.freeze({});
  private binding: GroupAddressSpaceBinding | undefined;
  private breaker: MemoryGroupCopyOnWriteBreak | undefined;
  private breaking = false;
  constructor(binding: GroupAddressSpaceBinding) {
    const buffer = binding.memory.buffer as ArrayBufferLike;
    if (!(buffer instanceof SharedArrayBuffer)
        || !Number.isSafeInteger(binding.root) || binding.root < PAGE || binding.root % PAGE
        || !Number.isSafeInteger(binding.maximumPages) || binding.maximumPages < 1
        || binding.maximumPages > 65536
        || binding.root + G.MEMORY_GROUP_ROOT_HEADER_BYTES + binding.maximumPages * 4
          > binding.memory.buffer.byteLength) {
      throw new ProcessAddressFault('metadata');
    }
    this.binding = { ...binding };
    this.breaker = binding.breakCopyOnWrite;
    this.current();
  }
  /** A process Worker learns its channel only when it binds its imports. It
   * supplies that transport once; the kernel Worker supplies it at birth. */
  bindCopyOnWriteBreak(breaker: MemoryGroupCopyOnWriteBreak): void {
    if (this.breaker) throw new ProcessAddressFault('metadata');
    this.breaker = breaker;
  }
  /** Use `breaker` for the writes `operation` makes, then restore the bound
   * transport. The kernel Worker binds the entry that makes the write. */
  withCopyOnWriteBreak<T>(breaker: MemoryGroupCopyOnWriteBreak, operation: () => T): T {
    const outer = this.breaker;
    this.breaker = breaker;
    try { return operation(); } finally { if (this.binding) this.breaker = outer; }
  }
  private readonly breakPage: MemoryGroupCopyOnWriteBreak = address => {
    // Without a transport this source has no break authority: the write
    // faults as it did before copy-on-write. A break that reaches another
    // break (its own channel write) would mean fork aliased a channel page.
    if (!this.breaker) return G.MEMORY_GROUP_HOST_ACCESS_PROTECTION;
    if (this.breaking) return G.MEMORY_GROUP_HOST_ACCESS_METADATA;
    this.breaking = true;
    try { return this.breaker(address); } finally { this.breaking = false; }
  };
  private current(): { binding: GroupAddressSpaceBinding; pages: number } {
    const binding = this.binding;
    if (!binding) throw new ProcessAddressFault('retired');
    binding.assertLive();
    const length = memoryGroupAccess(binding.memory).length(binding.root, binding.maximumPages);
    if (length < 0n) throw new ProcessAddressFault('metadata');
    return { binding, pages: Number(length) / PAGE };
  }
  get byteLength(): number { return this.current().pages * PAGE; }
  /** This drops actual platform references, without granting reuse. */
  detachHostAccess(): void { this.binding = undefined; this.breaker = undefined; }
  private checkedBounds(address: number, length: number): GroupAddressSpaceBinding {
    const { binding, pages } = this.current();
    range(address, length, pages * PAGE);
    return binding;
  }
  private accessFault(result: number): never {
    if (result === G.MEMORY_GROUP_HOST_ACCESS_BOUNDS) throw new ProcessAddressFault('bounds');
    if (result === G.MEMORY_GROUP_HOST_ACCESS_PROTECTION) throw new ProcessAddressFault('protection');
    if (result === G.MEMORY_GROUP_HOST_ACCESS_NO_MEMORY) throw new ProcessAddressFault('nomem');
    throw new ProcessAddressFault('metadata');
  }
  checkAccessRange(address: number, length: number, access: 'read' | 'write'): void {
    if (access !== 'read' && access !== 'write') throw new ProcessAddressFault('metadata');
    const binding = this.checkedBounds(address, length);
    const result = memoryGroupAccess(binding.memory).check(binding.root, binding.maximumPages,
      BigInt(address), BigInt(length), access === 'read' ? READ : WRITE);
    if (result !== 0) this.accessFault(result);
  }
  private plan(address: number, length: number, rights: number): { binding: GroupAddressSpaceBinding; spans: Span[] } {
    // Collect every authorized span before the caller touches the backing.
    const binding = this.checkedBounds(address, length);
    const native = memoryGroupAccess(binding.memory);
    if (rights & (WRITE | PRIVATE)) {
      // Rust breaks every copy-on-write page first. No wait separates this
      // from the spans below, so no fork can alias a page again meanwhile.
      const result = native.private(binding.root, binding.maximumPages, BigInt(address), BigInt(length), rights, this.breakPage);
      if (result !== 0) this.accessFault(result);
      this.current();
    }
    const spans: Span[] = [];
    let at = address, remaining = length;
    while (remaining) {
      const packed = BigInt.asUintN(64, native.span(binding.root, binding.maximumPages, BigInt(at), BigInt(remaining), rights));
      const physical = Number(packed & 0xffffffffn), size = Number(packed >> 32n);
      if (!physical || !size || size > remaining) {
        const fault = native.check(binding.root, binding.maximumPages, BigInt(at), BigInt(remaining), rights);
        this.accessFault(fault);
      }
      spans.push({ physical, length: size });
      at += size; remaining -= size;
    }
    return { binding, spans };
  }
  readBytes(address: number, length: number): Uint8Array<ArrayBuffer> {
    const { binding, spans } = this.plan(address, length, READ);
    const result = new Uint8Array(length);
    let at = 0;
    for (const span of spans) {
      result.set(new Uint8Array(binding.memory.buffer, span.physical, span.length), at);
      at += span.length;
    }
    return result;
  }
  /** Check output authority before a host callback without publishing bytes.
   * The eventual store must still revalidate after that callback returns.
   */
  checkWritableRange(address: number, length: number): void {
    this.checkAccessRange(address, length, 'write');
  }
  /** Break every copy-on-write page of a range the caller is about to
   * write, and write nothing. A caller with several outputs breaks them all
   * first, so a refused break leaves no earlier output in place. The caller
   * must not wait between this and its writes: a fork meanwhile could alias
   * a page again, and the write would then break it itself. */
  breakForWrite(address: number, length: number): void {
    this.plan(address, length, WRITE);
  }
  writeBytes(address: number, source: Uint8Array): void {
    const { binding, spans } = this.plan(address, source.byteLength, WRITE);
    const copy = snapshot(source);
    let at = 0;
    for (const span of spans) {
      new Uint8Array(binding.memory.buffer, span.physical, span.length)
        .set(copy.subarray(at, at + span.length));
      at += span.length;
    }
  }
  fillBytes(address: number, length: number, value: number): void {
    const { binding, spans } = this.plan(address, length, WRITE);
    for (const span of spans) {
      fillMemoryBytes(binding.memory, span.physical, span.length, value);
    }
  }
  private atomicWord(address: number, rights: number): { binding: GroupAddressSpaceBinding; physical: number; word: Int32Array } {
    if (address % 4) throw new ProcessAddressFault('bounds');
    const { binding, spans } = this.plan(address, 4, rights);
    const physical = spans[0].physical;
    return { binding, physical, word: new Int32Array(binding.memory.buffer, physical, 1) };
  }
  atomicLoadI32(address: number): number { return Atomics.load(this.atomicWord(address, READ).word, 0); }
  atomicStoreI32(address: number, value: number): number { return Atomics.store(this.atomicWord(address, WRITE).word, 0, value); }
  atomicCompareExchangeI32(address: number, expected: number, replacement: number): number {
    return Atomics.compareExchange(this.atomicWord(address, READ | WRITE).word, 0, expected, replacement);
  }
  private atomicU64(address: number, rights: number): BigUint64Array {
    if (address % 8) throw new ProcessAddressFault('bounds');
    const { binding, spans } = this.plan(address, 8, rights);
    return new BigUint64Array(binding.memory.buffer, spans[0].physical, 1);
  }
  atomicLoadU64(address: number): bigint { return Atomics.load(this.atomicU64(address, READ), 0); }
  atomicStoreU64(address: number, value: bigint): bigint { return Atomics.store(this.atomicU64(address, WRITE), 0, value); }
  notifyI32(address: number, count: number): number {
    checkNotifyCount(count);
    // Notify wakes waiters on this image's own frame, so it breaks first.
    const { binding, physical } = this.atomicWord(address, READ | PRIVATE);
    return publishMemoryGroupNotification(binding.memory, physical, count, () => {});
  }
  /** Internal Worker IPC request wake. This word is observed natively by
   * the kernel; the caller has not entered its guest completion wait yet. */
  notifyKernelObserverI32(address: number, count: number): number {
    checkNotifyCount(count);
    // No break: the kernel observes this channel word's physical frame, and
    // fork copies every channel page instead of aliasing it.
    return Atomics.notify(this.atomicWord(address, READ).word, 0, count);
  }
  publishBytes(address: number, source: Uint8Array, signalAddress: number, signalValue: number, count: number): number {
    const { binding, spans } = this.plan(address, source.byteLength, WRITE);
    const { physical, word } = this.atomicWord(signalAddress, WRITE);
    checkNotifyCount(count);
    const copy = snapshot(source);
    // Allocate both sides of every copy before locking or publishing. Even a
    // source subarray allocates a view and can fail after an earlier store.
    const destinations = spans.map(span => new Uint8Array(binding.memory.buffer, span.physical, span.length));
    let offset = 0;
    const sources = destinations.map(destination => {
      const source = copy.subarray(offset, offset + destination.length);
      offset += destination.length;
      return source;
    });
    const publish = () => {
      for (let index = 0; index < destinations.length; index++) destinations[index].set(sources[index]);
      Atomics.store(word, 0, signalValue);
    };
    return publishMemoryGroupNotification(binding.memory, physical, count, publish);
  }
}
