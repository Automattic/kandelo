/**
 * `kandelo.syscall-submit.v1` and `.v2`: how a program's filled-in channel
 * request reaches the kernel (docs/program-extensions.md). Both versions use
 * the same transport; version 2 changes only how a handler returns.
 *
 * The kernel carries the wasm32 submit module (crates/syscall-submit). The
 * kernel worker reads and compiles it once; each process and thread Worker
 * instantiates it on its program's memory and hands the program the export
 * that fits the Worker: in-thread kernel or not, heap safepoints or not.
 * Programs whose memory the module cannot import (grouped address spaces,
 * wasm64) get the same transport in JavaScript.
 */
import {
  CH_STATUS,
  CHANNEL_STATUS_PENDING,
  CHANNEL_STATUS_TEARDOWN,
  DIRECT_FALLBACK,
  SYSCALL_SUBMIT_EXPORT_CHANNEL_BOUNDED,
  SYSCALL_SUBMIT_EXPORT_CHANNEL_UNBOUNDED,
  SYSCALL_SUBMIT_EXPORT_DIRECT_BOUNDED,
  SYSCALL_SUBMIT_EXPORT_DIRECT_UNBOUNDED,
  SYSCALL_SUBMIT_HOST_DIRECT,
  SYSCALL_SUBMIT_HOST_HEAP_SAFEPOINT,
  SYSCALL_SUBMIT_HOST_MODULE,
} from "./generated/abi";
import {
  SYSCALL_SUBMIT_IMPORT,
  SYSCALL_SUBMIT_INVALID_ARGUMENT,
  SYSCALL_SUBMIT_MODULE,
  SYSCALL_SUBMIT2_IMPORT,
  SYSCALL_SUBMIT2_MODULE,
} from "./generated/program-extensions";
import {
  createHeapSafepointImport,
  engineHoldsHeapAccessWhileWaiting,
  HEAP_SAFEPOINT_INTERVAL_NS,
} from "./heap-safepoint";
import { GroupProcessAddressSpace } from "./process-address-space";
import type { ProcessMemorySource } from "./process-memory-views";
import { waitForGroupedChannelCompletion } from "./channel-completion-wait";
import { trapProcessWorker } from "./fork-worker-import-exceptions";
import type { GroupedWorkerWait32 } from "./worker-channel-ipc";
import { wasmModuleImports } from "./wasm-module-reflection";
import { noteProcessMemoryInstance } from "./wasm-instance-retention";

type SubmitFunction = (channel: number | bigint, flags: number, reserved: number) => number;

/** The submit module's own exports handed to programs. */
const submitModuleExports = new WeakSet<object>();

/**
 * Whether `implementation` is a submit module export: Wasm that runs no host
 * code, so import routing must pass it through unwrapped and keep the
 * program's call Wasm-to-Wasm.
 */
export function isSyscallSubmitModuleExport(implementation: unknown): boolean {
  return typeof implementation === "function" && submitModuleExports.has(implementation);
}

/** Whether this Worker's engine needs bounded waits with heap safepoints. */
function needsHeapSafepoints(): boolean {
  return engineHoldsHeapAccessWhileWaiting(
    (globalThis as { navigator?: { userAgent?: string } }).navigator?.userAgent,
  );
}

export interface SyscallSubmitOptions {
  /** The compiled submit module, from the kernel worker. */
  module: WebAssembly.Module | undefined;
  /** The program's memory, as its Worker instantiates the program on it. */
  memory: ProcessMemorySource;
  ptrWidth: 4 | 8;
  /** This Worker's in-thread kernel entry, when it has one. */
  direct?: (channel: bigint) => number;
  /** A grouped address space's translated wait. */
  groupedWait32?: GroupedWorkerWait32;
}

/**
 * The program's `kandelo.syscall-submit.v1` or `.v2` import namespace, or
 * none when `program` imports neither (programs linked before the
 * extension). Both versions deliver requests the same way; what version 2
 * adds is kernel behavior the kernel applies from the image's imports.
 */
export function syscallSubmitImports(
  program: WebAssembly.Module,
  options: SyscallSubmitOptions,
): Record<string, Record<string, WebAssembly.ImportValue>> {
  const modules = new Set(wasmModuleImports(program).map((entry) => entry.module));
  const imports: Record<string, Record<string, WebAssembly.ImportValue>> = {};
  for (const [module, name] of [
    [SYSCALL_SUBMIT_MODULE, SYSCALL_SUBMIT_IMPORT],
    [SYSCALL_SUBMIT2_MODULE, SYSCALL_SUBMIT2_IMPORT],
  ] as const) {
    if (modules.has(module)) imports[module] = { [name]: syscallSubmitFunction(options) };
  }
  return imports;
}

function syscallSubmitFunction(options: SyscallSubmitOptions): WebAssembly.ImportValue {
  const { memory, ptrWidth } = options;
  if (memory instanceof GroupProcessAddressSpace) {
    if (typeof options.groupedWait32 !== "function") {
      throw new Error("grouped syscall submit requires its replica-bound translated wait");
    }
    return groupedSubmit(memory, options.groupedWait32);
  }
  if (ptrWidth === 8) return memory64Submit(memory);
  if (options.module === undefined) {
    // WHY: every kernel carries the module and every kernel worker sends it.
    // A Worker without it is a wiring defect, not a reason to run slower.
    throw new Error("the kernel worker sent no syscall submit module to this Worker");
  }
  const heapSafepoints = needsHeapSafepoints();
  const direct = options.direct;
  const hostImports = {
    // [RUNTIME-WORKAROUND: JSC-BLOCKED-WAIT-GC-STARVATION] Only the
    // bounded exports call it; see host/src/heap-safepoint.ts.
    [SYSCALL_SUBMIT_HOST_HEAP_SAFEPOINT]: createHeapSafepointImport(),
    // A Wasm function (the direct kernel's trampoline), so the in-thread
    // call stays Wasm-to-Wasm. Only the direct exports call it.
    [SYSCALL_SUBMIT_HOST_DIRECT]: direct ?? ((): number => DIRECT_FALLBACK),
  };
  const instance = new WebAssembly.Instance(options.module, {
    env: { memory },
    [SYSCALL_SUBMIT_HOST_MODULE]: hostImports,
  });
  // [RUNTIME-WORKAROUND: JSC-SHARED-MEMORY-GROW-INSTANCE-TEARDOWN] It
  // imports process memory like the program it serves.
  noteProcessMemoryInstance(instance);
  const name = direct
    ? (heapSafepoints ? SYSCALL_SUBMIT_EXPORT_DIRECT_BOUNDED : SYSCALL_SUBMIT_EXPORT_DIRECT_UNBOUNDED)
    : (heapSafepoints ? SYSCALL_SUBMIT_EXPORT_CHANNEL_BOUNDED : SYSCALL_SUBMIT_EXPORT_CHANNEL_UNBOUNDED);
  const submit = instance.exports[name] as WebAssembly.ExportValue & object;
  submitModuleExports.add(submit);
  return submit;
}

/** Version 1 defines no flags. */
function invalid(flags: number, reserved: number): boolean {
  return flags !== 0 || reserved !== 0;
}

/** A grouped address space: channel offsets are virtual bytes. */
function groupedSubmit(space: GroupProcessAddressSpace, wait32: GroupedWorkerWait32): SubmitFunction {
  return (channel, flags, reserved) => {
    if (invalid(flags, reserved)) return SYSCALL_SUBMIT_INVALID_ARGUMENT;
    const status = Number(channel) + CH_STATUS;
    space.atomicStoreI32(status, CHANNEL_STATUS_PENDING);
    space.notifyKernelObserverI32(status, 1);
    waitForGroupedChannelCompletion(wait32, status);
    if (space.atomicLoadI32(status) === CHANNEL_STATUS_TEARDOWN) trapProcessWorker();
    return 0;
  };
}

/** A wasm64 program's own memory, until a memory64 submit module exists. */
function memory64Submit(memory: WebAssembly.Memory): SubmitFunction {
  const heapSafepoint = createHeapSafepointImport();
  return (channel, flags, reserved) => {
    if (invalid(flags, reserved)) return SYSCALL_SUBMIT_INVALID_ARGUMENT;
    const words = new Int32Array(memory.buffer);
    const index = (Number(channel) + CH_STATUS) / 4;
    Atomics.store(words, index, CHANNEL_STATUS_PENDING);
    Atomics.notify(words, index, 1);
    // [RUNTIME-WORKAROUND: JSC-BLOCKED-WAIT-GC-STARVATION] Bounded as the
    // submit module's waits are. A retired channel (TEARDOWN) traps, as the
    // module does.
    let bound = needsHeapSafepoints() ? HEAP_SAFEPOINT_INTERVAL_NS : -1n;
    while (Atomics.load(words, index) === CHANNEL_STATUS_PENDING) {
      const timeout = bound > 0n ? Number(bound / 1_000_000n) : Infinity;
      if (Atomics.wait(words, index, CHANNEL_STATUS_PENDING, timeout) === "timed-out") {
        bound = heapSafepoint();
      }
    }
    if (Atomics.load(words, index) === CHANNEL_STATUS_TEARDOWN) trapProcessWorker();
    return 0;
  };
}
