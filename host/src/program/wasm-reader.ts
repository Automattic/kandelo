/**
 * An instance of the kernel's reader of Wasm files (`crates/wasm-reader`).
 *
 * WHY never in a program's Worker: Chromium can hold about 120 Wasm memories,
 * and those of a Worker that waits in a system call are never collected. The
 * kernel's Worker has one, and the generator Worker (`program/fork-resume-service.ts`).
 */
import { WASM_READER_INITIAL_PAGES, WASM_READER_MAX_PAGES, WASM_READER_VERSION } from "../generated/abi.ts";

interface ReaderExports {
  wr_version(): number;
  wr_contract(): number;
  wr_program(length: number, stamped: number): number;
  wr_facts(): number;
  wr_library(length: number, loader: number): number;
  wr_record(): number;
  wr_record_length(): number;
  wr_debug(length: number): number;
  wr_text(length: number): number;
  wr_stack(length: number, known: number, version: number, capacity: number, maximum: number): number;
}

/** The kernel's reader of Wasm files, on a memory of its own. */
export interface Reader {
  readonly memory: WebAssembly.Memory;
  readonly exports: ReaderExports;
  /** Fill `into` with the reader's bytes at `from`. */
  copy<Into extends Uint8Array>(from: number, into: Into): Into;
}

/** Start the reader. `file` is what it reads while one of its functions runs. */
export function startReader(module: WebAssembly.Module, file: () => Uint8Array): Reader {
  const memory = new WebAssembly.Memory({ initial: WASM_READER_INITIAL_PAGES, maximum: WASM_READER_MAX_PAGES });
  const instance = new WebAssembly.Instance(module, {
    env: {
      memory,
      wr_read: (offset: number, length: number, destination: number): number => {
        const from = offset >>> 0;
        const part = file().subarray(from, from + (length >>> 0));
        if (part.byteLength !== length >>> 0) return -1;
        new Uint8Array(memory.buffer).set(part, destination >>> 0);
        return 0;
      },
    },
  });
  const exports = instance.exports as unknown as ReaderExports;
  if (exports.wr_version() !== WASM_READER_VERSION) {
    throw new Error("the kernel's reader of Wasm files has another version; rebuild the kernel");
  }
  return {
    memory, exports,
    copy(from, into) {
      into.set(new Uint8Array(memory.buffer, from >>> 0, into.length));
      return into;
    },
  };
}
