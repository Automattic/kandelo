/** The fork state of threads that no kernel Worker started, for tests. */
import { readFileSync } from "node:fs";
import { resolveBinary } from "../../src/binary-resolver";
import { attachDirectKernel, type GuestMappings, type ThreadKernel } from "../../src/direct/direct-kernel-instance";
import { readImportSignatures } from "../../src/direct/wasm-import-signatures";
import { readImportedMemoryLimits } from "../../src/constants";
import { ForkCore } from "../../src/fork-core";

/** One machine: the real kernel with one process, and any number of its threads. */
export class ForkCoreMachine {
  readonly #bytes = readFileSync(resolveBinary("kernel.wasm"));
  readonly #module = new WebAssembly.Module(this.#bytes);
  readonly #imports = readImportSignatures(this.#bytes);
  readonly #memory: WebAssembly.Memory;
  readonly #pid: number;
  #owner = 100;
  /** How many threads needed their state in the kernel. */
  attached = 0;

  constructor() {
    const { minimum } = readImportedMemoryLimits(this.#bytes.buffer.slice(
      this.#bytes.byteOffset, this.#bytes.byteOffset + this.#bytes.byteLength) as ArrayBuffer);
    this.#memory = new WebAssembly.Memory({ initial: minimum, maximum: 16384, shared: true });
    const env = Object.fromEntries(this.#imports.filter(({ module }) => module === "env").map(({ name, kind, result }) =>
      [name, kind === "memory" ? this.#memory : () => (result === 0x7e ? 0n : 0)]));
    const kernel = new WebAssembly.Instance(this.#module, { env } as WebAssembly.Imports).exports;
    this.#pid = (kernel.kernel_create_process as () => number)();
  }

  kernel(guest: WebAssembly.Memory, ptrWidth: 4 | 8, mappings: GuestMappings): ThreadKernel {
    this.attached++;
    return attachDirectKernel({
      kernelId: 1, module: this.#module, memory: this.#memory, imports: this.#imports, growGate: 0,
      pid: this.#pid, tid: this.#pid, owner: this.#owner++, syscalls: false, lifeLock: "",
      clock: { timeOrigin: 0, realtimeMinusMonotonicNs: 0n },
    }, guest, ptrWidth, mappings)!.kernel();
  }

  /** A thread that only marks tables: its kernel gets a memory of its own, since it must be shared. */
  thread(guest: WebAssembly.Memory, label: string): ForkCore {
    const shared = new WebAssembly.Memory({ initial: 2, maximum: 2, shared: true });
    return new ForkCore(guest, 4, 65536, () => this.kernel(shared, 4, noMappings), label);
  }
}

const noMappings: GuestMappings = {
  map: () => { throw new Error("this test maps no memory"); },
  unmap: () => { throw new Error("this test maps no memory"); },
};
