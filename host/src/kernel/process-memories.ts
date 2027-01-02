/**
 * The memories of a computer's programs, as far as an engine is needed.
 *
 * When one may be made, when to wait and when to give up is the kernel's
 * decision (`runtime_core::program_control::memory`). This makes a memory
 * when told to, and reports what became of it.
 *
 * WHY JavaScript: memories and their collection are the engine's
 * (Implementation Language Contract).
 */
import type { GroupPlace } from "./group-place";
import { WASM_PAGE_SIZE } from "../shared/constants";
import { PROGRAM_CONTROL } from "../generated/abi";
import type { ProcessLayout } from "./process-layout";
import {
  copyProcessAddressSpace, DEFAULT_FORK_ADDRESS_SPACE_COPY, isEngineMemoryRefusal, newProcessMemory,
  type ForkAddressSpaceCopy, type ProcessMemoryAllocationRequest,
} from "../program/process-memory";
import { prepareChannel } from "../program/process-memory-views";

const { facts: FACT, effects: EFFECT } = PROGRAM_CONTROL;

/** The kernel refused a program its memory. */
export class ProcessMemoryRefusedError extends Error {
  constructor(readonly errno: number) {
    super(`No memory for the program (errno ${errno})`);
    this.name = "ProcessMemoryRefusedError";
  }
}

/** The memory of a new program that no Worker runs yet. */
export interface FreshProcessMemory {
  readonly memory: WebAssembly.Memory;
  readonly memoryLease: ProcessMemoryLease;
  readonly layout: ProcessLayout;
  /** For a program in a memory group, whose memory this is. */
  readonly place?: GroupPlace;
}

/** Make the memory that the kernel's `layout` asks for. */
export async function createFreshProcessMemory(
  memories: ProcessMemories,
  layout: ProcessLayout | undefined,
): Promise<FreshProcessMemory> {
  if (layout === undefined) throw new Error("an ordinary program has no memory layout");
  const memoryLease = await memories.fresh(layout);
  try {
    prepareChannel(memoryLease.memory, layout.channelOffset);
    return { memory: memoryLease.memory, memoryLease, layout };
  } catch (error) {
    // Nothing else can know this memory yet.
    memoryLease.release();
    throw error;
  }
}

/** One user of a process memory. The memory ends with its last one. */
export interface ProcessMemoryLease {
  /** Throws once the lease is released. */
  readonly memory: WebAssembly.Memory;
  /** Another user of the same memory: a vfork child. */
  retainAlias(): ProcessMemoryLease;
  /** `surely` says that nothing is left that could use the memory. */
  release(surely?: boolean): void | Promise<void>;
}

/** What the driver of the computer's programs lends to them. */
export interface ProcessMemoryReporter {
  /** Whether a kernel is left to answer. */
  readonly alive: boolean;
  nextId(): number;
  tell(fact: { kind: number; program: number; a?: number; b?: number }): void;
  /** Resolves once the kernel has taken what it was told, and is free. */
  told(): Promise<void>;
}

export interface ProcessMemoriesOptions {
  /** The most all memories may have together. */
  readonly maxTotalBytes: number;
  /** Make a memory somewhere else than here. */
  readonly createMemoryAsync?: (
    request: Readonly<ProcessMemoryAllocationRequest>,
  ) => Promise<WebAssembly.Memory>;
  readonly forkCopy?: ForkAddressSpaceCopy;
  /** Called after a memory ended, to make the engine collect it sooner. */
  readonly pressCollector?: (endedBytes: number) => void;
}

interface Wanted {
  make(): WebAssembly.Memory | Promise<WebAssembly.Memory>;
  resolve(lease: ProcessMemoryLease): void;
  reject(error: unknown): void;
}

interface Used {
  readonly id: number;
  readonly memory: WebAssembly.Memory;
  users: number;
}

function pagesOf(memory: WebAssembly.Memory): number {
  return memory.buffer.byteLength / WASM_PAGE_SIZE;
}

export class ProcessMemories {
  readonly #reporter: ProcessMemoryReporter;
  readonly #options: ProcessMemoriesOptions;
  readonly #wanted = new Map<number, Wanted>();
  readonly #used = new Map<number, Used>();
  /** How many objects of an ended or used memory the engine still has. */
  readonly #uncollected = new Map<number, number>();
  readonly #observed = new WeakSet<object>();
  readonly #registry = new FinalizationRegistry<number>((id) => this.#collected(id));
  #closed = false;

  constructor(reporter: ProcessMemoryReporter, options: ProcessMemoriesOptions) {
    this.#reporter = reporter;
    this.#options = options;
    // Every memory has a page, so the pages limit how many there are.
    const pages = Math.max(1, Math.floor(options.maxTotalBytes / WASM_PAGE_SIZE));
    reporter.tell({ kind: FACT.memoryLimits, program: 0, a: pages, b: pages });
  }

  get live(): { memories: number; users: number } {
    let users = 0;
    for (const used of this.#used.values()) users += used.users;
    return { memories: this.#used.size, users };
  }

  /** A memory for a new program. */
  fresh(request: ProcessMemoryAllocationRequest): Promise<ProcessMemoryLease> {
    return this.#want(request.initialPages, () =>
      this.#options.createMemoryAsync?.(request) ?? newProcessMemory(request));
  }

  /**
   * A copy of a fork parent's memory. `admit` runs again before each try and
   * without a yield to the copy: another thread of the parent runs on, and an
   * exec there can replace it while this waits.
   */
  forkClone(
    parent: WebAssembly.Memory, ptrWidth: 4 | 8, maximumPages: number, admit: () => void,
  ): Promise<ProcessMemoryLease> {
    const { createMemoryAsync, forkCopy = DEFAULT_FORK_ADDRESS_SPACE_COPY } = this.#options;
    // A memory that is made elsewhere needs a second copy in the meantime.
    const pages = pagesOf(parent) * (createMemoryAsync ? 2 : 1);
    return this.#want(pages, () => {
      admit();
      const source = parent.buffer;
      const request = { ptrWidth, initialPages: pagesOf(parent), maximumPages };
      if (createMemoryAsync === undefined) {
        const memory = newProcessMemory(request);
        copyProcessAddressSpace(forkCopy, memory.buffer, source);
        return memory;
      }
      const snapshot = new ArrayBuffer(source.byteLength);
      copyProcessAddressSpace(forkCopy, snapshot, source);
      return createMemoryAsync(request).then((memory) => {
        copyProcessAddressSpace(forkCopy, memory.buffer, snapshot);
        return memory;
      });
    });
  }

  /** An object that keeps `memory` from being collected. */
  observe(memory: WebAssembly.Memory, target: object): void {
    for (const used of this.#used.values()) if (used.memory === memory) this.#observe(used.id, target);
  }

  /** Perform an effect about memory `id`. False if there is no such memory. */
  perform(kind: number, id: number, errno: number): boolean {
    const wanted = this.#wanted.get(id);
    if (wanted === undefined) return false;
    if (kind === EFFECT.refuseMemory) {
      this.#wanted.delete(id);
      wanted.reject(new ProcessMemoryRefusedError(errno));
    } else if (kind === EFFECT.makeMemory) {
      this.#make(id, wanted);
    } else {
      return false;
    }
    return true;
  }

  /** The computer is gone. Throws if a memory is still in use. */
  close(): void {
    if (this.#used.size !== 0) throw new Error(`${this.#used.size} process memories are still in use`);
    this.#closed = true;
    for (const wanted of this.#wanted.values()) wanted.reject(new Error("The computer is gone"));
    this.#wanted.clear();
  }

  #want(pages: number, make: Wanted["make"]): Promise<ProcessMemoryLease> {
    return new Promise((resolve, reject) => {
      if (this.#closed || !this.#reporter.alive) throw new Error("The computer is gone");
      let inUse = 0;
      for (const { memory } of this.#used.values()) inUse += pagesOf(memory);
      const id = this.#reporter.nextId();
      this.#wanted.set(id, { make, resolve, reject });
      this.#reporter.tell({ kind: FACT.memoryWanted, program: id, a: pages, b: inUse });
    });
  }

  #make(id: number, wanted: Wanted): void {
    let made: WebAssembly.Memory | Promise<WebAssembly.Memory>;
    try {
      made = wanted.make();
    } catch (error) {
      this.#notMade(id, wanted, error);
      return;
    }
    if (made instanceof WebAssembly.Memory) this.#made(id, wanted, made);
    else made.then((memory) => this.#made(id, wanted, memory), (error) => this.#notMade(id, wanted, error));
  }

  #made(id: number, wanted: Wanted, memory: WebAssembly.Memory): void {
    if (!this.#wanted.delete(id)) return;
    const used: Used = { id, memory, users: 0 };
    this.#used.set(id, used);
    this.#observe(id, memory);
    this.#observe(id, memory.buffer);
    this.#reporter.tell({ kind: FACT.memoryMade, program: id, a: pagesOf(memory) });
    const lease = this.#lease(used);
    // What follows enters the kernel. Before that report, it would be refused
    // and lose a turn.
    void this.#reporter.told().then(() => wanted.resolve(lease));
  }

  #notMade(id: number, wanted: Wanted, error: unknown): void {
    if (!this.#wanted.has(id)) return;
    if (isEngineMemoryRefusal(error)) {
      this.#reporter.tell({ kind: FACT.memoryRefused, program: id });
      return;
    }
    this.#wanted.delete(id);
    this.#reporter.tell({ kind: FACT.memoryUnwanted, program: id });
    wanted.reject(error);
  }

  #lease(used: Used): ProcessMemoryLease {
    used.users += 1;
    // A released lease must not keep the memory: records of ended programs
    // live on for a while.
    let held: Used | undefined = used;
    const need = (): Used => {
      if (held === undefined) throw new Error("Process memory lease is released");
      return held;
    };
    return {
      get memory() { return need().memory; },
      retainAlias: () => this.#lease(need()),
      release: () => {
        const released = need();
        held = undefined;
        released.users -= 1;
        if (released.users === 0) this.#ended(released);
      },
    };
  }

  #ended({ id, memory }: Used): void {
    this.#used.delete(id);
    // A program can have grown it, which gives it a new buffer.
    this.#observe(id, memory.buffer);
    this.#reporter.tell({ kind: FACT.memoryEnded, program: id, a: pagesOf(memory) });
    this.pressCollector(memory.buffer.byteLength);
  }

  /** Memory of this size was given up: make the engine collect it sooner. */
  pressCollector(endedBytes: number): void {
    // Collecting takes milliseconds here. A turn later, the parent of the
    // program that ended has gone on.
    if (this.#options.pressCollector) setTimeout(this.#options.pressCollector, 0, endedBytes);
  }

  #observe(id: number, target: object): void {
    if (this.#observed.has(target)) return;
    this.#observed.add(target);
    this.#uncollected.set(id, (this.#uncollected.get(id) ?? 0) + 1);
    this.#registry.register(target, id);
  }

  #collected(id: number): void {
    const left = this.#uncollected.get(id)! - 1;
    this.#uncollected.set(id, left);
    if (left !== 0 || this.#used.has(id)) return;
    this.#uncollected.delete(id);
    if (!this.#closed) this.#reporter.tell({ kind: FACT.memoryCollected, program: id });
  }
}
