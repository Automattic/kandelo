import { WASM_PAGE_SIZE } from "./constants";
import { ProcessAddressFault } from "./process-address-space";

/** Byte size of one page table: one 4-byte entry per 64 KiB wasm32 page. */
export const PAGE_TABLE_BYTES = 4 * 65536;
/** Byte offset of the free-page list head inside a group header. */
const GROUP_FREE_OFFSET = 8;
/** Byte offset, in a rooted group header, of the page count of the root. */
const GROUP_ROOT_END_OFFSET = 16;
/** Request of the root form of `wasm-memory-instrument` for `rootFault`. */
export const ROOT_FAULT_SYSCALL = 0x7ffffff0;
/** Echo word of a thread that has not started: it holds no translation. */
export const STOP_QUIET = -1;
/** Byte offset of the per-page sharer counts inside a group header. */
export const GROUP_SHARERS_OFFSET = WASM_PAGE_SIZE;
/** Byte size of a group header: allocator page, then one count per page. */
export const GROUP_HEADER_BYTES = GROUP_SHARERS_OFFSET + PAGE_TABLE_BYTES;

const COW_BIT = 1;
const BUSY_BIT = 2;
const PAGE_SHIFT = 16;
const PAGE_INDEX_MASK = 0xffff;
/** Marks a page number in the free list, so that page 0 differs from "none". */
const FREE_PAGE = 0x10000;
const PAGE_OFFSET_MASK = WASM_PAGE_SIZE - 1;
const STOPPED_OWNED = 1;
const STOPPED_SHARED = 2;

// WHY: kernel imports translate guest addresses while a scratch lease is
// live, and leases can cross arbitrary host callbacks. Capture every
// byte-access intrinsic before those callbacks can replace a prototype method,
// as kernel-scratch.ts does for the bytes it moves.
const IntrinsicUint8Array = Uint8Array;
const IntrinsicInt32Array = Int32Array;
const IntrinsicBigUint64Array = BigUint64Array;
const intrinsicApply = Reflect.apply;
const intrinsicMathMin = Math.min;
const intrinsicMathCeil = Math.ceil;
const IntrinsicBigInt = BigInt;
const IntrinsicNumber = Number;
const intrinsicNumberIsSafeInteger = Number.isSafeInteger;
const intrinsicUint8ArraySet = IntrinsicUint8Array.prototype.set;
const intrinsicUint8ArraySubarray = IntrinsicUint8Array.prototype.subarray;
const intrinsicUint8ArrayCopyWithin = IntrinsicUint8Array.prototype.copyWithin;
const intrinsicUint8ArrayFill = IntrinsicUint8Array.prototype.fill;
const intrinsicAtomicsLoad = Atomics.load;
const intrinsicAtomicsStore = Atomics.store;
const intrinsicAtomicsNotify = Atomics.notify;
const intrinsicAtomicsAdd = Atomics.add;
const intrinsicAtomicsSub = Atomics.sub;
const intrinsicAtomicsCompareExchange = Atomics.compareExchange;
const intrinsicMemoryGrow = WebAssembly.Memory.prototype.grow;
const intrinsicMemoryBuffer = Function.prototype.call.bind(
  Object.getOwnPropertyDescriptor(WebAssembly.Memory.prototype, "buffer")!.get!,
) as (memory: WebAssembly.Memory) => ArrayBufferLike;
const intrinsicTypedArrayBuffer = Function.prototype.call.bind(
  Object.getOwnPropertyDescriptor(
    Object.getPrototypeOf(IntrinsicUint8Array.prototype),
    "buffer",
  )!.get!,
) as (view: ArrayBufferView) => ArrayBufferLike;
const intrinsicTypedArrayLength = Function.prototype.call.bind(
  Object.getOwnPropertyDescriptor(
    Object.getPrototypeOf(IntrinsicUint8Array.prototype),
    "length",
  )!.get!,
) as (view: ArrayBufferView) => number;

/**
 * Address-space mode for programs rewritten by `wasm-memory-instrument`.
 * `"copy"` gives each such process a Memory of its own, used at the identity
 * mapping. `"share"` gives each such process a group header and translates
 * host access through its page tables.
 */
export type ForkMemory = "copy" | "share";

/** `count` guest pages from virtual page `page`. */
export interface PageRun {
  page: number;
  count: number;
}

/**
 * Physical placement of one process inside a shared Memory, as set by
 * `wasm-memory-instrument`: `table` is the value of the program's
 * `__memory_table_base` global and `group` the value of its
 * `__memory_group_base` global.
 */
export interface PageTableLocation {
  readonly table: number;
  readonly group: number;
  /**
   * Value of `__memory_stop_base` for the thread whose Worker holds this
   * location: the physical offset of the thread's stop words.
   */
  readonly stop?: number;
  /**
   * Set for a process of a group whose first process, the root, keeps each
   * page at its own address. The root grows from page 0 up; the other
   * processes of the group take pages from `maximumPages` down.
   */
  readonly rooted?: { readonly root: boolean; readonly maximumPages: number };
}

/** The echo word of the thread that this Worker runs, when it has stop words. */
let threadEcho: { words: Int32Array; index: number } | undefined;

/** Name the stop words of the thread that this Worker runs. */
export function bindThreadStopWords(memory: WebAssembly.Memory, stop: number): void {
  threadEcho = { words: new Int32Array(memory.buffer), index: stop / 4 + 1 };
  Atomics.compareExchange(threadEcho.words, threadEcho.index, STOP_QUIET, 0);
}

/**
 * Run `wait`, which blocks this Worker outside a syscall and reads no guest
 * memory.
 *
 * WHY: the kernel worker waits for each thread of a rooted group to answer
 * its stop words. A thread that blocks in JavaScript reaches no poll, so it
 * marks itself as a thread that holds no translation.
 */
export function waitQuietly(wait: () => void): void {
  if (!threadEcho) return wait();
  Atomics.store(threadEcho.words, threadEcho.index, STOP_QUIET);
  Atomics.notify(threadEcho.words, threadEcho.index);
  try {
    wait();
  } finally {
    Atomics.store(threadEcho.words, threadEcho.index, 0);
  }
}

/** The address spaces of each rooted group, as the kernel worker holds them. */
const rootedGroups = new WeakMap<WebAssembly.Memory, Set<ForkShareAddressSpace>>();

/**
 * Store the place of the page tables, of the group header and of the stop
 * words in an instance of a program rewritten by `wasm-memory-instrument`,
 * before its guest code runs.
 */
export function bindPageTable(instance: WebAssembly.Instance, location: PageTableLocation): void {
  (instance.exports.__memory_table_base as WebAssembly.Global).value = location.table;
  (instance.exports.__memory_group_base as WebAssembly.Global).value = location.group;
  (instance.exports.__memory_stop_base as WebAssembly.Global).value = location.stop!;
}

/** One physical run that a process took as a whole from its group. */
interface OwnedRun {
  page: number;
  count: number;
  /** Pages of the run that no process maps any more. */
  free: number;
}

/** Byte size of the stop words of one thread: the request and its echo. */
export const STOP_WORDS_BYTES = 8;

/**
 * The guest-virtual view of one process's linear memory.
 *
 * A program rewritten by `wasm-memory-instrument` translates every access
 * through a per-process page table. Read entries hold `physical - virtual`
 * per 64 KiB page; write entries hold the same delta plus a copy-on-write bit
 * and a copy-in-progress bit. Host accesses must use the same translation,
 * and a host write to a shared page must copy it first, exactly as the
 * guest's copy-on-write helper does.
 *
 * This is not a memory-sharing group (`GroupProcessAddressSpace`): the page
 * tables belong to the program, the host owns the pages, and no page has
 * access rights.
 */
export class ForkShareAddressSpace {
  #words: Int32Array | null = null;
  #longs: BigUint64Array | null = null;
  #bytes: Uint8Array | null = null;
  #owned: OwnedRun[] = [];
  /** Free runs of the group, shared by the address spaces of one thread. */
  #pool: PageRun[] = [];
  #pages = 0;
  #stopped: Uint8Array | null = null;
  /**
   * Set by the kernel worker on a root: wait until no thread of `moved`
   * holds a translation that it loaded before the call.
   */
  gracePeriod?: (moved: readonly ForkShareAddressSpace[]) => void;
  /** Set by the Worker of a root: ask the kernel worker for `rootFault`. */
  requestRootFault?: (address: number) => void;

  /**
   * `owner` names the realm that creates the space. The kernel worker is the
   * `"host"`: it grows the space, so it knows its size. A process `"worker"`
   * does not see the growth, so its bound is the size of the Memory.
   */
  constructor(
    readonly memory: WebAssembly.Memory,
    readonly location: PageTableLocation,
    readonly owner: "host" | "worker" = "host",
  ) {
    this.#pages = intrinsicTypedArrayLength(this.#byteView()) / WASM_PAGE_SIZE;
    // WHY: a new group owns every page of its Memory. The first process
    // starts the allocator there; a zero allocator would hand out page 0.
    const rooted = location.rooted;
    if (!rooted) {
      intrinsicAtomicsCompareExchange(this.#view(), location.group / 4, 0, this.#pages);
      return;
    }
    if (owner !== "host") return;
    if (rooted.root) {
      intrinsicAtomicsStore(this.#view(), location.group / 4, rooted.maximumPages);
      intrinsicAtomicsStore(this.#view(), (location.group + GROUP_ROOT_END_OFFSET) / 4, this.#pages);
    }
    let group = rootedGroups.get(memory);
    if (!group) rootedGroups.set(memory, group = new Set());
    group.add(this);
  }

  /** Byte size of the guest-virtual address space. */
  get byteLength(): number {
    if (this.owner === "worker") return intrinsicTypedArrayLength(this.#byteView());
    return this.#pages * WASM_PAGE_SIZE;
  }

  /**
   * Extend the guest-virtual address space to cover `endOffset`.
   *
   * WHY: in a group, the pages after a process's last page can hold another
   * process's copies, so growth cannot be `memory.grow` alone. The new
   * virtual pages map to one fresh physical run from the group allocator.
   * For a process that has not forked, that run starts at the same page
   * number, and the mapping stays the identity.
   */
  grow(endOffset: number): void {
    const pages = intrinsicMathCeil(endOffset / WASM_PAGE_SIZE);
    if (pages <= this.#pages) return;
    if (this.location.rooted?.root) {
      const words = this.#view();
      const rootEnd = (this.location.group + GROUP_ROOT_END_OFFSET) / 4;
      // The end moves before the test, and a member tests after it takes a
      // page, so one of the two sees the other.
      intrinsicAtomicsStore(words, rootEnd, pages);
      if (intrinsicAtomicsLoad(words, this.location.group / 4) < pages) {
        intrinsicAtomicsStore(words, rootEnd, this.#pages);
        throw new RangeError("fork group memory is full");
      }
      this.#growPhysical(pages);
      this.#pages = pages;
      return;
    }
    let page = this.#pages;
    for (; page < pages; page++) {
      const reused = this.#pop();
      if (reused < 0) break;
      intrinsicApply(intrinsicUint8ArrayFill, this.#byteView(), [
        0,
        reused << PAGE_SHIFT,
        (reused + 1) << PAGE_SHIFT,
      ]);
      this.#map(page, reused);
    }
    if (page < pages) {
      const fresh = this.#bump(pages - page);
      for (let index = 0; page + index < pages; index++) this.#map(page + index, fresh + index);
    }
    this.#pages = pages;
  }

  /**
   * Give the pages of an exited process back to its group.
   *
   * WHY: no Worker of the process may run during or after this call. A
   * Worker that still runs would write pages that another process now owns.
   */
  release(): void {
    const { table, group } = this.location;
    const words = this.#view();
    const sharers = (group + GROUP_SHARERS_OFFSET) / 4;
    for (let page = 0; page < this.#pages; page++) {
      const entry = words[this.#slot(page << PAGE_SHIFT, PAGE_TABLE_BYTES)];
      this.#unmap((page + (entry >> PAGE_SHIFT)) & PAGE_INDEX_MASK, sharers);
    }
    const tablePages = 2 * PAGE_TABLE_BYTES / WASM_PAGE_SIZE;
    const tableRun = this.#ownedRun(table >>> PAGE_SHIFT);
    if (tableRun !== null) tableRun.free += tablePages;
    for (let index = 0; index < this.#owned.length; index++) {
      const { page, count, free } = this.#owned[index];
      // A run with a page that another process still maps stays out of use.
      if (free === count) this.#pool[this.#pool.length] = { page, count };
    }
    this.#owned = [];
    this.#pages = 0;
    rootedGroups.get(this.memory)?.delete(this);
  }

  /**
   * Physical page of the one unshared run that holds the `count` guest pages
   * from `page`, for pages the host accesses at their physical offset.
   *
   * WHY: the guest writes its syscall channel through the tables while the
   * host reads it at a fixed physical offset. A shared page would move on the
   * guest's first write. Pages that already form one unshared run keep it
   * and their bytes; other pages get a new run that reads as zero.
   */
  privateRun(page: number, count: number): number {
    this.grow((page + count) * WASM_PAGE_SIZE);
    if (this.location.rooted?.root) {
      for (let index = 0; index < count; index++) this.writable((page + index) << PAGE_SHIFT);
      return page;
    }
    const first = this.#view()[this.#slot(page << PAGE_SHIFT, PAGE_TABLE_BYTES)];
    let kept = (first & (COW_BIT | BUSY_BIT)) === 0;
    for (let index = 1; kept && index < count; index++) {
      kept = this.#view()[this.#slot((page + index) << PAGE_SHIFT, PAGE_TABLE_BYTES)] === first;
    }
    if (kept) return page + (first >> PAGE_SHIFT);

    const fresh = this.#allocate(count);
    const words = this.#view();
    const sharers = (this.location.group + GROUP_SHARERS_OFFSET) / 4;
    for (let index = 0; index < count; index++) {
      const entry = intrinsicAtomicsLoad(words, this.#slot((page + index) << PAGE_SHIFT, PAGE_TABLE_BYTES));
      this.#unmap((page + index + (entry >> PAGE_SHIFT)) & PAGE_INDEX_MASK, sharers);
      this.#map(page + index, fresh + index);
    }
    return fresh;
  }

  /** Physical byte offset of a guest address, for a read. */
  readable(address: number): number {
    return (address + this.#view()[this.#slot(address, 0)]) >>> 0;
  }

  /** Physical byte offset of a guest address, for a write. */
  writable(address: number): number {
    let entry = this.#view()[this.#slot(address, PAGE_TABLE_BYTES)];
    if (entry & COW_BIT) entry = this.#copyOnWrite(address);
    return (address + entry) >>> 0;
  }

  /**
   * Physical byte offset of `length` guest bytes at `address` when one
   * physical run holds them for a read, or -1 when they must be split.
   */
  readableRun(address: number, length: number): number {
    this.#checkRange(address, length);
    const words = this.#view();
    const delta = words[this.#slot(address, 0)];
    const end = address + length;
    for (let page = (address >>> PAGE_SHIFT) + 1; page * WASM_PAGE_SIZE < end; page++) {
      if (words[this.#slot(page << PAGE_SHIFT, 0)] !== delta) return -1;
    }
    return (address + delta) >>> 0;
  }

  /** Copy `length` guest bytes at `address` into a new buffer. */
  readBytes(address: number, length: number): Uint8Array {
    this.#checkRange(address, length);
    const bytes = new IntrinsicUint8Array(length);
    let offset = 0;
    while (offset < length) {
      const size = this.#runLength(address + offset, length - offset);
      const physical = this.readable(address + offset);
      intrinsicApply(intrinsicUint8ArraySet, bytes, [
        intrinsicApply(intrinsicUint8ArraySubarray, this.#byteView(), [physical, physical + size]),
        offset,
      ]);
      offset += size;
    }
    return bytes;
  }

  /** Copy `bytes` to guest memory at `address`. */
  writeBytes(address: number, bytes: Uint8Array): void {
    const length = intrinsicTypedArrayLength(bytes);
    this.#checkRange(address, length);
    let offset = 0;
    while (offset < length) {
      const size = this.#runLength(address + offset, length - offset);
      const physical = this.writable(address + offset);
      intrinsicApply(intrinsicUint8ArraySet, this.#byteView(), [
        intrinsicApply(intrinsicUint8ArraySubarray, bytes, [offset, offset + size]),
        physical,
      ]);
      offset += size;
    }
  }

  /**
   * Create the address space of a fork child inside the same Memory.
   *
   * The child gets its own tables with the parent's entries. Every mapped
   * page becomes shared: both write entries get the copy-on-write bit, and
   * the page's count grows by one. The pages of `privateRuns` are the
   * exception. The host reads and writes those control pages at their
   * physical offset, so the child gets a copy of each run in one physical
   * run, and the parent keeps its pages unshared.
   *
   * WHY: no thread of the parent may run during this call. A thread that
   * loaded a write entry before the bit was set would write a shared page
   * in place. `stopWrites` parks the threads that run.
   */
  fork(privateRuns: readonly PageRun[]): ForkShareAddressSpace {
    const { table, group } = this.location;
    const tablePages = 2 * PAGE_TABLE_BYTES / WASM_PAGE_SIZE;
    const isPrivate = this.#privatePages(privateRuns);
    let privateCount = 0;
    for (let run = 0; run < privateRuns.length; run++) privateCount += privateRuns[run].count;
    this.#stopped = null;
    const rooted = this.location.rooted;
    if (rooted) this.#growPhysical(rooted.maximumPages);
    const fresh = this.#takeRun(tablePages + privateCount);
    const childTable = fresh << PAGE_SHIFT;
    const bytes = this.#byteView();
    intrinsicApply(intrinsicUint8ArrayCopyWithin, bytes, [
      childTable,
      table,
      table + 2 * PAGE_TABLE_BYTES,
    ]);
    const child = new ForkShareAddressSpace(this.memory, {
      table: childTable,
      group,
      rooted: rooted && { root: false, maximumPages: rooted.maximumPages },
    });
    child.#pages = this.#pages;
    child.#pool = this.#pool;
    child.#owned = [{ page: fresh, count: tablePages + privateCount, free: 0 }];

    const words = this.#view();
    const sharers = (group + GROUP_SHARERS_OFFSET) / 4;
    for (let page = 0; page < this.#pages; page++) {
      if (isPrivate[page]) continue;
      const address = page << PAGE_SHIFT;
      const slot = this.#slot(address, PAGE_TABLE_BYTES);
      const entry = (intrinsicAtomicsLoad(words, slot) | COW_BIT) & ~BUSY_BIT;
      const physical = (page + (entry >> PAGE_SHIFT)) & PAGE_INDEX_MASK;
      intrinsicAtomicsAdd(words, sharers + physical, 1);
      intrinsicAtomicsStore(words, slot, entry);
      intrinsicAtomicsStore(words, child.#slot(address, PAGE_TABLE_BYTES), entry);
    }

    let firstPrivate = fresh + tablePages;
    for (let run = 0; run < privateRuns.length; run++) {
      const { page, count } = privateRuns[run];
      const delta = (firstPrivate - page) << PAGE_SHIFT;
      for (let index = 0; index < count; index++) {
        const address = (page + index) << PAGE_SHIFT;
        const source = this.readable(address);
        const target = (firstPrivate + index) << PAGE_SHIFT;
        intrinsicApply(intrinsicUint8ArrayCopyWithin, bytes, [target, source, source + WASM_PAGE_SIZE]);
        intrinsicAtomicsStore(words, child.#slot(address, 0), delta);
        intrinsicAtomicsStore(words, child.#slot(address, PAGE_TABLE_BYTES), delta);
      }
      firstPrivate += count;
    }
    return child;
  }

  /**
   * Make every store of the process wait, before a `fork` that shares pages
   * while other threads of the process run.
   *
   * WHY: a running thread cannot be stopped from outside. With the
   * copy-on-write bit and the lock bit set on every page, the next store of
   * a thread enters the copy-on-write helper, and the helper parks the
   * thread while its stop word is set. The pages of `privateRuns` stay
   * writable: a thread writes its syscall request there. `fork` or
   * `resumeWrites` must follow.
   */
  stopWrites(privateRuns: readonly PageRun[]): void {
    const isPrivate = this.#privatePages(privateRuns);
    const stopped = new IntrinsicUint8Array(this.#pages);
    const words = this.#view();
    for (let page = 0; page < this.#pages; page++) {
      if (isPrivate[page]) continue;
      const slot = this.#slot(page << PAGE_SHIFT, PAGE_TABLE_BYTES);
      for (;;) {
        const entry = intrinsicAtomicsLoad(words, slot);
        // A thread is copying this page; it clears both bits when it ends.
        if (entry & BUSY_BIT) continue;
        if (intrinsicAtomicsCompareExchange(words, slot, entry, entry | COW_BIT | BUSY_BIT) !== entry) continue;
        stopped[page] = entry & COW_BIT ? STOPPED_SHARED : STOPPED_OWNED;
        break;
      }
    }
    this.#stopped = stopped;
  }

  /** Undo `stopWrites` when no `fork` follows. */
  resumeWrites(): void {
    const stopped = this.#stopped!;
    const words = this.#view();
    for (let page = 0; page < intrinsicTypedArrayLength(stopped); page++) {
      if (stopped[page] === 0) continue;
      const slot = this.#slot(page << PAGE_SHIFT, PAGE_TABLE_BYTES);
      const kept = stopped[page] === STOPPED_SHARED ? COW_BIT : 0;
      intrinsicAtomicsStore(words, slot, words[slot] & ~(COW_BIT | BUSY_BIT) | kept);
    }
    this.#stopped = null;
  }

  /** Set `length` guest bytes at `address` to `value`. */
  fillBytes(address: number, length: number, value: number): void {
    this.#checkRange(address, length);
    let offset = 0;
    while (offset < length) {
      const size = this.#runLength(address + offset, length - offset);
      const physical = this.writable(address + offset);
      intrinsicApply(intrinsicUint8ArrayFill, this.#byteView(), [value, physical, physical + size]);
      offset += size;
    }
  }

  /** The 32-bit word at the guest address `address`, for `Atomics`. */
  atomicWord(address: number): Int32Array {
    // The translation can grow the Memory, so it runs before the buffer read.
    const offset = this.#atomicOffset(address, 4);
    return new IntrinsicInt32Array(intrinsicMemoryBuffer(this.memory), offset, 1);
  }

  /** The 64-bit word at the guest address `address`, for `Atomics`. */
  atomicLong(address: number): BigUint64Array {
    const offset = this.#atomicOffset(address, 8);
    return new IntrinsicBigUint64Array(intrinsicMemoryBuffer(this.memory), offset, 1);
  }

  /** Refuse `length` guest bytes at `address` that the process does not map. */
  checkAccessRange(address: number, length: number): void {
    this.#checkRange(address, length);
  }

  /**
   * Copy `source` to `address`, then store `signalValue` in the word at
   * `signalAddress` and wake `count` waiters of that word.
   */
  publishBytes(
    address: number,
    source: Uint8Array,
    signalAddress: number,
    signalValue: number,
    count: number,
  ): number {
    this.#checkRange(address, intrinsicTypedArrayLength(source));
    const signal = this.atomicWord(signalAddress);
    this.writeBytes(address, source);
    intrinsicAtomicsStore(signal, 0, signalValue);
    return intrinsicAtomicsNotify(signal, 0, count);
  }

  /** Take one physical run of `count` pages that this process owns as a whole. */
  #allocate(count: number): number {
    const fresh = this.#takeRun(count);
    this.#owned[this.#owned.length] = { page: fresh, count, free: 0 };
    return fresh;
  }

  /**
   * Take one physical run of `count` pages from the group: a free run of
   * that size, or new pages. The run reads as zero.
   */
  #takeRun(count: number): number {
    let fresh = 0;
    for (let index = 0; fresh === 0 && index < this.#pool.length; index++) {
      if (this.#pool[index].count !== count) continue;
      fresh = this.#pool[index].page;
      this.#pool[index] = this.#pool[this.#pool.length - 1];
      this.#pool.length -= 1;
      intrinsicApply(intrinsicUint8ArrayFill, this.#byteView(), [
        0,
        fresh << PAGE_SHIFT,
        (fresh + count) << PAGE_SHIFT,
      ]);
    }
    return fresh || this.#bump(count);
  }

  /** Map the guest page `page` to the unshared physical page `physical`. */
  #map(page: number, physical: number): void {
    const address = page << PAGE_SHIFT;
    const delta = (physical - page) << PAGE_SHIFT;
    const words = this.#view();
    intrinsicAtomicsStore(words, this.#slot(address, 0), delta);
    intrinsicAtomicsStore(words, this.#slot(address, PAGE_TABLE_BYTES), delta);
  }

  /**
   * Drop one mapping of the physical page `physical`. The page becomes free
   * when no process maps it: it joins its owned run, or the free list.
   */
  #unmap(physical: number, sharers: number): void {
    if (intrinsicAtomicsSub(this.#view(), sharers + physical, 1) !== 0) return;
    const run = this.#ownedRun(physical);
    if (run === null) {
      this.#push(physical);
      return;
    }
    intrinsicAtomicsStore(this.#view(), sharers + physical, 0);
    run.free += 1;
  }

  #ownedRun(physical: number): OwnedRun | null {
    for (let index = 0; index < this.#owned.length; index++) {
      const run = this.#owned[index];
      if (physical >= run.page && physical < run.page + run.count) return run;
    }
    return null;
  }

  /**
   * Take one page from the free list of the group, or -1 when it is empty.
   *
   * WHY: the head holds the page in its low half and a change count in its
   * high half. The count makes a compare-exchange fail when another thread
   * took and returned the same page in between. The count word of a free
   * page holds the next free page.
   */
  #pop(): number {
    const { group } = this.location;
    const head = (group + GROUP_FREE_OFFSET) / 8;
    const sharers = (group + GROUP_SHARERS_OFFSET) / 4;
    for (;;) {
      const longs = this.#longView();
      const current = intrinsicAtomicsLoad(longs, head);
      const marked = IntrinsicNumber(current & 0xffffffffn);
      if (marked === 0) return -1;
      const page = marked & PAGE_INDEX_MASK;
      const next = intrinsicAtomicsLoad(this.#view(), sharers + page) >>> 0;
      const changed = ((current >> 32n) + 1n & 0xffffffffn) << 32n | IntrinsicBigInt(next);
      if (intrinsicAtomicsCompareExchange(longs, head, current, changed) !== current) continue;
      intrinsicAtomicsStore(this.#view(), sharers + page, 0);
      return page;
    }
  }

  /** Put the page `physical`, which no process maps, on the free list. */
  #push(physical: number): void {
    const { group } = this.location;
    const head = (group + GROUP_FREE_OFFSET) / 8;
    const sharers = (group + GROUP_SHARERS_OFFSET) / 4;
    for (;;) {
      const longs = this.#longView();
      const current = intrinsicAtomicsLoad(longs, head);
      intrinsicAtomicsStore(this.#view(), sharers + physical, IntrinsicNumber(current & 0xffffffffn));
      const changed = ((current >> 32n) + 1n & 0xffffffffn) << 32n | IntrinsicBigInt(physical | FREE_PAGE);
      if (intrinsicAtomicsCompareExchange(longs, head, current, changed) === current) return;
    }
  }

  /** Take `count` contiguous new physical pages from the group allocator. */
  #bump(count: number): number {
    const allocator = this.location.group / 4;
    if (this.location.rooted) {
      const rootEnd = (this.location.group + GROUP_ROOT_END_OFFSET) / 4;
      for (;;) {
        const low = intrinsicAtomicsLoad(this.#view(), allocator);
        if (intrinsicAtomicsCompareExchange(this.#view(), allocator, low, low - count) !== low) continue;
        if (low - count < intrinsicAtomicsLoad(this.#view(), rootEnd)) {
          throw new RangeError("fork group memory is full");
        }
        return low - count;
      }
    }
    for (;;) {
      const fresh = intrinsicAtomicsLoad(this.#view(), allocator);
      // Grow before the allocator moves: a refused grow then leaks no pages.
      this.#growPhysical(fresh + count);
      if (intrinsicAtomicsCompareExchange(this.#view(), allocator, fresh, fresh + count) === fresh) {
        return fresh;
      }
    }
  }

  #growPhysical(pages: number): void {
    const delta = pages - intrinsicTypedArrayLength(this.#byteView()) / WASM_PAGE_SIZE;
    if (delta <= 0) return;
    intrinsicApply(intrinsicMemoryGrow, this.memory, [delta]);
  }

  /**
   * WHY: every thread of the process must reach the same physical word, so
   * the word is on a page that the process owns. The write translation
   * copies a shared page first.
   */
  #atomicOffset(address: number, size: number): number {
    this.#checkRange(address, size);
    if (address % size) throw new ProcessAddressFault("bounds");
    return this.writable(address);
  }

  #checkRange(address: number, length: number): void {
    const limit = this.byteLength;
    if (!intrinsicNumberIsSafeInteger(address) || !intrinsicNumberIsSafeInteger(length)
        || address < 0 || length < 0 || address > limit || length > limit - address) {
      throw new ProcessAddressFault("bounds");
    }
  }

  #privatePages(privateRuns: readonly PageRun[]): Uint8Array {
    const isPrivate = new IntrinsicUint8Array(this.#pages);
    for (let run = 0; run < privateRuns.length; run++) {
      const { page, count } = privateRuns[run];
      intrinsicApply(intrinsicUint8ArrayFill, isPrivate, [1, page, page + count]);
    }
    return isPrivate;
  }

  #runLength(address: number, remaining: number): number {
    return intrinsicMathMin(remaining, WASM_PAGE_SIZE - (address & PAGE_OFFSET_MASK));
  }

  #view(): Int32Array {
    const buffer = intrinsicMemoryBuffer(this.memory);
    if (this.#words === null || intrinsicTypedArrayBuffer(this.#words) !== buffer) {
      this.#words = new IntrinsicInt32Array(buffer);
    }
    return this.#words;
  }

  #longView(): BigUint64Array {
    const buffer = intrinsicMemoryBuffer(this.memory);
    if (this.#longs === null || intrinsicTypedArrayBuffer(this.#longs) !== buffer) {
      this.#longs = new IntrinsicBigUint64Array(buffer);
    }
    return this.#longs;
  }

  #byteView(): Uint8Array {
    const buffer = intrinsicMemoryBuffer(this.memory);
    if (this.#bytes === null || intrinsicTypedArrayBuffer(this.#bytes) !== buffer) {
      this.#bytes = new IntrinsicUint8Array(buffer);
    }
    return this.#bytes;
  }

  #slot(address: number, table: number): number {
    return (this.location.table + table) / 4 + (address >>> PAGE_SHIFT);
  }

  /**
   * Make the page of `address` writable for the root, in place.
   *
   * WHY: the root runs loads with no translation, so its pages cannot move.
   * The members that share the page move to a copy. A member thread can
   * hold the old place of the page between its table load and its data
   * load, so the page stays shared until `gracePeriod` returns.
   */
  rootFault(address: number): number {
    if (this.owner !== "host") {
      this.requestRootFault!(address);
      return 0;
    }
    const writeSlot = this.#slot(address, PAGE_TABLE_BYTES);
    for (;;) {
      const entry = intrinsicAtomicsLoad(this.#view(), writeSlot);
      if ((entry & COW_BIT) === 0) return 0;
      if (entry & BUSY_BIT) continue;
      if (intrinsicAtomicsCompareExchange(this.#view(), writeSlot, entry, entry | BUSY_BIT) === entry) break;
    }
    const physical = address >>> PAGE_SHIFT;
    const sharers = (this.location.group + GROUP_SHARERS_OFFSET) / 4 + physical;
    if (intrinsicAtomicsLoad(this.#view(), sharers) !== 0) this.#evict(physical, sharers);
    intrinsicAtomicsStore(this.#view(), writeSlot, 0);
    return 0;
  }

  /** Move every member that maps the root page `physical` to one copy of it. */
  #evict(physical: number, sharers: number): void {
    const address = physical << PAGE_SHIFT;
    const moved: ForkShareAddressSpace[] = [];
    for (const member of rootedGroups.get(this.memory)!) {
      if (member === this || physical >= member.#pages) continue;
      const slot = member.#slot(address, PAGE_TABLE_BYTES);
      for (;;) {
        const entry = intrinsicAtomicsLoad(this.#view(), slot);
        // A member with another delta has its own copy of the page.
        if ((entry & ~BUSY_BIT) !== COW_BIT) break;
        // A thread of the member copies the page; it ends with another delta.
        if (entry & BUSY_BIT) continue;
        if (intrinsicAtomicsCompareExchange(this.#view(), slot, entry, entry | BUSY_BIT) !== entry) continue;
        moved[moved.length] = member;
        break;
      }
    }
    if (moved.length === 0) return;
    let fresh = this.#pop();
    if (fresh < 0) fresh = this.#bump(1);
    intrinsicApply(intrinsicUint8ArrayCopyWithin, this.#byteView(), [
      fresh << PAGE_SHIFT,
      address,
      address + WASM_PAGE_SIZE,
    ]);
    const words = this.#view();
    const delta = (fresh - physical) << PAGE_SHIFT;
    const shared = moved.length > 1 ? COW_BIT : 0;
    intrinsicAtomicsStore(words, sharers - physical + fresh, moved.length - 1);
    for (let index = 0; index < moved.length; index++) {
      intrinsicAtomicsStore(words, moved[index].#slot(address, 0), delta);
      intrinsicAtomicsStore(words, moved[index].#slot(address, PAGE_TABLE_BYTES), delta | shared);
    }
    this.gracePeriod!(moved);
    intrinsicAtomicsSub(this.#view(), sharers, moved.length);
  }

  /**
   * WHY: this mirrors the guest helper emitted by `wasm-memory-instrument`
   * step for step, including the lock bit, because host writes and guest
   * threads can fault on the same page at the same time.
   */
  #copyOnWrite(address: number): number {
    if (this.location.rooted?.root) return this.rootFault(address);
    const { group } = this.location;
    const readSlot = this.#slot(address, 0);
    const writeSlot = this.#slot(address, PAGE_TABLE_BYTES);
    let entry: number;
    for (;;) {
      const words = this.#view();
      entry = intrinsicAtomicsLoad(words, writeSlot);
      if ((entry & COW_BIT) === 0) return entry;
      if (entry & BUSY_BIT) continue;
      if (intrinsicAtomicsCompareExchange(words, writeSlot, entry, entry | BUSY_BIT) === entry) break;
    }

    const delta = entry & ~(COW_BIT | BUSY_BIT);
    const page = address >>> PAGE_SHIFT;
    const physical = (page + (delta >> PAGE_SHIFT)) & PAGE_INDEX_MASK;
    const sharers = (group + GROUP_SHARERS_OFFSET) / 4 + physical;
    if (intrinsicAtomicsLoad(this.#view(), sharers) === 0) {
      intrinsicAtomicsStore(this.#view(), writeSlot, delta);
      return delta;
    }

    let fresh = this.#pop();
    if (fresh < 0) fresh = this.#bump(1);
    intrinsicApply(intrinsicUint8ArrayCopyWithin, this.#byteView(), [
      fresh << PAGE_SHIFT,
      physical << PAGE_SHIFT,
      (physical + 1) << PAGE_SHIFT,
    ]);
    const copied = (fresh - page) << PAGE_SHIFT;
    const words = this.#view();
    intrinsicAtomicsStore(words, readSlot, copied);
    intrinsicAtomicsStore(words, writeSlot, copied);
    // The other owner left during the copy: no process maps the old page.
    if (intrinsicAtomicsSub(words, sharers, 1) === 0) this.#push(physical);
    return copied;
  }
}
