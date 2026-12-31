/** The fork state of threads that no kernel Worker started, for tests. */
import { readFileSync } from "node:fs";
import { resolveBinary } from "../../src/shared/binary-resolver";
import type { ThreadKernel } from "../../src/direct/direct-kernel-instance";
import { ForkCore } from "../../src/program/fork-core";
import { guestCopies, importSignatures, kernelMemory, selfAttach, stubImports } from "../../../tests/kernel-sync/wasm-types.mjs";

/** How a test's program maps memory. */
export interface TestMappings {
  allocate(bytes: number): number;
  deallocate(address: number, bytes: number): void;
}

/** One machine: the real kernel with one process, and any number of its threads. */
export class ForkCoreMachine {
  readonly #bytes = readFileSync(resolveBinary("kernel.wasm"));
  readonly #module = new WebAssembly.Module(this.#bytes);
  readonly #imports = importSignatures(this.#bytes);
  readonly #memory: WebAssembly.Memory = kernelMemory(this.#imports);
  readonly #pid: number;
  /** How many threads needed their state in the kernel. */
  attached = 0;

  constructor() {
    const kernel = new WebAssembly.Instance(this.#module, stubImports(this.#imports, this.#memory)).exports;
    this.#pid = (kernel.kernel_create_process as () => number)();
  }

  /** A thread whose system call channel would be at `channel`, 64 KiB behind the word that names its saved stack. */
  thread(
    guest: WebAssembly.Memory,
    label: string,
    { channel = 65536, ptrWidth = 4, mappings }: { channel?: number; ptrWidth?: 4 | 8; mappings?: TestMappings } = {},
  ): ForkCore {
    return new ForkCore(guest, ptrWidth, channel, () => this.#attach(guest, mappings), label);
  }

  #attach(guest: WebAssembly.Memory, mappings: TestMappings | undefined): ThreadKernel {
    const errno = (act: () => number): number => {
      try { return act(); } catch (error) { return -((error as { errno?: number }).errno ?? 5); }
    };
    const exports = new WebAssembly.Instance(this.#module, stubImports(this.#imports, this.#memory, {
      ...guestCopies(this.#memory, { get memory() { return new Uint8Array(guest.buffer); } }),
      host_proc_map: (bytes: bigint) => BigInt(errno(() => mappings!.allocate(Number(bytes)))),
      host_proc_unmap: (address: bigint, bytes: bigint) =>
        errno(() => (mappings!.deallocate(Number(address), Number(bytes)), 0)),
      // A program in no group shares no page.
      host_proc_make_private: () => 0,
    })).exports as Record<string, (...values: (number | bigint)[]) => number | bigint>;
    selfAttach(exports, this.#memory, this.#pid, 100 + this.attached++);
    return {
      call: (name, ...values) => exports[`kernel_fork_core_${name}`]!(...values),
      read: (address, bytes) => new Uint8Array(this.#memory.buffer, address, bytes).slice(),
    };
  }
}
