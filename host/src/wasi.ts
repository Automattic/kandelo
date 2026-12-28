/**
 * WASI Preview 1 programs. The kernel carries the module that makes their
 * calls (crates/wasi); each program's Worker instantiates it on the program's
 * memory and gives the program its exports, so a call stays inside Wasm.
 */
import {
  WASI_EXPORT_START, WASI_HOST_CHANNEL, WASI_HOST_MODULE, WASI_HOST_SUBMIT, WASI_PROGRAM_MODULE,
} from "./generated/abi";
import { noteProcessMemoryInstance } from "./wasm-instance-retention";
import { wasmModuleExports, wasmModuleImports } from "./wasm-module-reflection";

/** Whether `program` is written for WASI Preview 1, the only version here. */
export function isWasiProgram(program: WebAssembly.Module): boolean {
  return wasmModuleImports(program).some((entry) => entry.module === WASI_PROGRAM_MODULE);
}

/** Refuse a program whose memory the kernel cannot reach. */
export function assertWasiProgramCanRun(program: WebAssembly.Module, grouped: boolean): void {
  if (grouped) throw new Error("Grouped WASI execution is unsupported");
  if (wasmModuleExports(program).some((entry) => entry.name === "memory" && entry.kind === "memory")) {
    throw new Error(
      "WASI module defines its own memory. Only modules that import memory " +
        "(compiled with --import-memory) are supported.",
    );
  }
}

export interface WasiProgram {
  readonly imports: WebAssembly.Imports;
  /** Open the directory that the program's paths start at. */
  start(): void;
}

/** Make what a WASI program imports, for the program that has `memory`. */
export function wasiProgram(module: WebAssembly.Module, options: {
  memory: WebAssembly.Memory;
  channelOffset: number;
  /** The submit module's export for this Worker. */
  submit: WebAssembly.ImportValue;
  /** What every program gets from its host. */
  kernel: WebAssembly.ModuleImports;
}): WasiProgram {
  const { memory, channelOffset, submit, kernel } = options;
  // The program has one thread, so nothing grows its memory meanwhile.
  const instance = new WebAssembly.Instance(module, {
    env: { memory },
    [WASI_HOST_MODULE]: {
      [WASI_HOST_CHANNEL]: new WebAssembly.Global({ value: "i32", mutable: false }, channelOffset),
      [WASI_HOST_SUBMIT]: submit,
    },
    kernel,
  });
  // [RUNTIME-WORKAROUND: JSC-SHARED-MEMORY-GROW-INSTANCE-TEARDOWN]
  noteProcessMemoryInstance(instance);
  const { exports } = instance;
  return {
    imports: { [WASI_PROGRAM_MODULE]: exports as WebAssembly.ModuleImports },
    start: exports[WASI_EXPORT_START] as () => void,
  };
}
