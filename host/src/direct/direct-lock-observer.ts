// In-thread kernel: the Worker supervisor's view of the kernel lock.
//
// WHY JavaScript: this instantiates the kernel module in the supervisor's
// Worker, which only the JavaScript host can do (Implementation Language
// Contract). The lock's semantics stay in Rust: this calls the kernel's
// lock-observer exports (crates/kernel/src/wasm_api/direct.rs) and waits on
// the value they return.

import type { DirectKernelPreparation } from "./direct-workers";
import { noteKernelMemoryInstance } from "../program/wasm-instance-retention";
import { WaitAsyncDeliveryBound } from "../program/wait-async-delivery-bound";
import { BOOT_LOCK_OFFSET, instantiateOnKernelMemory } from "./direct-kernel-instance";

/** `kernel_sync::OWNER_MASK`: the holder bits of the lock word. */
const OWNER_MASK = 0x7fff_ffff;
/** Size of `KANDELO_DIRECT_OBSERVER_STACK` in crates/kernel/src/wasm_api/direct.rs. */
const OBSERVER_STACK_BYTES = 1024;

/**
 * A kernel instance on the shared kernel memory that never attaches and
 * never takes the kernel lock. It runs only the kernel's lock-observer
 * exports, which touch the lock's atomics, on a stack of its own
 * (`KANDELO_DIRECT_OBSERVER_STACK`), never the kernel Worker's.
 */
export class DirectLockObserver {
  readonly kernelId: number;
  readonly #memory: WebAssembly.Memory;
  readonly #holder: () => number;
  readonly #poisonIfHolder: (owner: number) => number;
  readonly #prepareWait: () => number;
  readonly #lockIndex: number;
  readonly #bootIndex: number;
  // [RUNTIME-WORKAROUND: WEBKIT-WORKER-WAITASYNC-LOST-WAKE] The supervisor
  // waits for a release with Atomics.waitAsync and may have nothing else to
  // do; on WebKit an idle Worker can miss that settlement.
  readonly #deliveryBound = new WaitAsyncDeliveryBound(globalThis, { hasWaiters: () => this.#waiters > 0 });
  #waiters = 0;

  constructor(preparation: DirectKernelPreparation) {
    const { kernelId, module, memory, imports, growGate } = preparation;
    this.kernelId = kernelId;
    this.#memory = memory;
    const env: Record<string, WebAssembly.ImportValue> = {};
    for (const imp of imports) {
      if (imp.module !== "env") continue;
      if (imp.kind === "memory") { env[imp.name] = memory; continue; }
      if (imp.kind !== "function") continue;
      // The observer exports reach no host import; one that did would be a
      // kernel defect, so it fails loudly instead of answering.
      const name = imp.name;
      env[name] = () => { throw new Error(`the kernel lock observer reached host import ${name}`); };
    }
    // [RUNTIME-WORKAROUND: JSC-SHARED-MEMORY-GROW-INSTANCE-TEARDOWN]
    // It imports the kernel memory, so it counts itself in the kernel's grow
    // gate while it instantiates; on JavaScriptCore it lives until its Worker
    // ends.
    const instance = instantiateOnKernelMemory(memory, growGate,
      () => new WebAssembly.Instance(module, { env }));
    noteKernelMemoryInstance(instance, memory);
    const kernel = instance.exports as Record<string, unknown>;
    const stack = kernel.KANDELO_DIRECT_OBSERVER_STACK as WebAssembly.Global | undefined;
    const stackPointer = kernel.__stack_pointer as WebAssembly.Global | undefined;
    if (!stack || !stackPointer) throw new Error("the kernel has no lock observer stack");
    const stackBase = Number(stack.value);
    if (stackBase + OBSERVER_STACK_BYTES > memory.buffer.byteLength) {
      throw new Error("kernel lock observer stack is outside kernel memory");
    }
    stackPointer.value = stackBase + OBSERVER_STACK_BYTES;
    this.#holder = kernel.kernel_direct_lock_holder as () => number;
    this.#poisonIfHolder = kernel.kernel_direct_poison_if_holder as (owner: number) => number;
    this.#prepareWait = kernel.kernel_direct_bkl_prepare_wait as () => number;
    const address = (kernel.kernel_direct_bkl_addr as () => number)();
    if (address % 4 !== 0 || address + 4 > memory.buffer.byteLength) {
      throw new Error(`kernel lock address ${address} is outside kernel memory`);
    }
    this.#lockIndex = address >>> 2;
    const boot = Number((kernel.KANDELO_DIRECT_BOOT as WebAssembly.Global).value) + BOOT_LOCK_OFFSET;
    if (boot % 4 !== 0 || boot + 4 > memory.buffer.byteLength) {
      throw new Error(`kernel boot area ${boot} is outside kernel memory`);
    }
    this.#bootIndex = boot >>> 2;
  }

  /** Owner id of the lock's holder, 1 for the kernel Worker, or 0. */
  holder(): number {
    return this.#holder() >>> 0;
  }

  /**
   * Worker `owner` is gone. If it holds the kernel lock it died inside
   * kernel code: poison the lock, which ends every wait for it. Returns
   * whether the lock is poisoned with `owner` as its holder.
   */
  poisonIfHolder(owner: number): boolean {
    return this.#poisonIfHolder(owner) === 1;
  }

  /**
   * Worker `owner` runs no code any more. If it ended while it attached, give
   * the boot area back, for which later Workers wait. Only with proof: a
   * Worker that still runs stands on the area's stack.
   */
  giveBootAreaBack(owner: number): void {
    const words = new Int32Array(this.#memory.buffer);
    if (Atomics.compareExchange(words, this.#bootIndex, owner, 0) === owner) Atomics.notify(words, this.#bootIndex);
  }

  /**
   * Resolve once Worker `owner` neither attaches to the kernel nor holds the
   * kernel lock, with no time limit. An attaching Worker has the boot area,
   * and waits for the kernel lock with it; ending it there would leave the
   * area taken for good, or the lock, if it just got it. A Worker holds the
   * lock only while its instance runs one syscall's
   * kernel code, and one that dies holding it is poisoned by the
   * supervisor's death handling, which ends this wait. A poisoned lock
   * resolves at once: nothing in it can be protected any more.
   */
  async waitUntilNotHeldBy(owner: number): Promise<void> {
    for (;;) {
      if (await this.#changes(this.#bootIndex, owner)) continue;
      if (this.holder() !== owner) return;
      // Marks the held word so the release wakes this wait.
      const expected = this.#prepareWait();
      if (expected === 0) continue;
      const named = expected & OWNER_MASK;
      if (named === 0) return; // poisoned
      if (named !== owner) continue;
      await this.#changes(this.#lockIndex, expected);
    }
  }

  /** Wait while the word at `index` is `value`. Whether it was. */
  async #changes(index: number, value: number): Promise<boolean> {
    const waited = Atomics.waitAsync(new Int32Array(this.#memory.buffer), index, value);
    if (!waited.async) return waited.value !== "not-equal";
    this.#waiters++;
    this.#deliveryBound.waiterArmed();
    try {
      await waited.value;
    } finally {
      if (--this.#waiters === 0) this.#deliveryBound.stop();
    }
    return true;
  }
}
