import { checkedWasmImportMemoryRange, type CheckedMemoryRange } from "./kernel-scratch";

export type KernelPointer = number | bigint;

/**
 * The kernel's memory as far as a host import may use it. With each call the
 * kernel names a place and how many bytes it has; an import reads and writes
 * nothing else. Bytes are always copied: nobody outside keeps a view of the
 * kernel's memory.
 */
export class LentMemory {
  readonly #memory: WebAssembly.Memory;
  readonly #pointerWidth: 4 | 8;

  constructor(memory: WebAssembly.Memory, pointerWidth: 4 | 8) {
    this.#memory = memory;
    this.#pointerWidth = pointerWidth;
  }

  #range(pointer: KernelPointer, length: KernelPointer): CheckedMemoryRange | undefined {
    try {
      return checkedWasmImportMemoryRange(this.#memory, pointer, length, this.#pointerWidth, "host import");
    } catch {
      return undefined;
    }
  }

  /** Whether the memory has the range. Ask before what cannot be undone. */
  holds(pointer: KernelPointer, length: KernelPointer): boolean {
    return this.#range(pointer, length) !== undefined;
  }

  /** Where the range begins, for Wasm code that reads the memory itself. */
  address(pointer: KernelPointer, length: KernelPointer): number | undefined {
    return this.#range(pointer, length)?.pointer;
  }

  /** A copy of the range, or undefined if the memory does not have it. */
  read(pointer: KernelPointer, length: KernelPointer): Uint8Array<ArrayBuffer> | undefined {
    const range = this.#range(pointer, length);
    return range && new Uint8Array(this.#memory.buffer).slice(range.pointer, range.end);
  }

  /** The same as text. Throws if the memory does not have it. */
  text(pointer: KernelPointer, length: KernelPointer): string {
    const bytes = this.read(pointer, length);
    if (bytes === undefined) throw new Error("EFAULT: the kernel named a text outside of its memory");
    return new TextDecoder().decode(bytes);
  }

  /** Copy `bytes` to `pointer`, or return false and write nothing. */
  write(pointer: KernelPointer, bytes: Uint8Array): boolean {
    const range = this.#range(pointer, bytes.byteLength);
    if (range !== undefined) new Uint8Array(this.#memory.buffer).set(bytes, range.pointer);
    return range !== undefined;
  }
}
