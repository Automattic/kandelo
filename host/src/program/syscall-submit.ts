/**
 * `kandelo.syscall-submit.v1` and `.v2`: how a program's filled-in channel
 * request reaches the kernel (docs/program-extensions.md). Both versions use
 * the same transport; version 2 changes only how a handler returns.
 *
 * The kernel carries the submit module (crates/syscall-submit) for memory32
 * and memory64 programs. The kernel worker reads and compiles both once (the
 * memory64 one only on an engine with memory64); each
 * process and thread Worker instantiates the one of its program's width on
 * the program's memory and hands the program the export that fits the
 * Worker: in-thread kernel or not, heap safepoints or not. Grouped address
 * spaces, whose addresses the module cannot translate, get the same
 * transport from direct/groupsubmit.wat for calls that run in-thread and
 * from JavaScript for the channel.
 */
import {
  CH_STATUS,
  CHANNEL_STATUS_IDLE,
  CHANNEL_STATUS_PENDING,
  CHANNEL_STATUS_TEARDOWN,
  DIRECT_FALLBACK,
  DIRECT_OFFERED_SYSCALLS,
  SYSCALL_SUBMIT_EXPORT_CHANNEL_BOUNDED,
  SYSCALL_SUBMIT_EXPORT_CHANNEL_UNBOUNDED,
  SYSCALL_SUBMIT_EXPORT_DIRECT_BOUNDED,
  SYSCALL_SUBMIT_EXPORT_DIRECT_UNBOUNDED,
  SYSCALL_SUBMIT_HOST_DIRECT,
  SYSCALL_SUBMIT_HOST_HEAP_SAFEPOINT,
  SYSCALL_SUBMIT_HOST_MODULE,
} from "../generated/abi";
import {
  SYSCALL_SUBMIT_IMPORT,
  SYSCALL_SUBMIT_INVALID_ARGUMENT,
  SYSCALL_SUBMIT_MODULE,
  SYSCALL_SUBMIT2_IMPORT,
  SYSCALL_SUBMIT2_MODULE,
} from "../generated/program-extensions";
import {
  createHeapSafepointImport,
  engineHoldsHeapAccessWhileWaiting,
  HEAP_SAFEPOINT_INTERVAL_NS,
} from "./heap-safepoint";
import { GroupProcessAddressSpace } from "./process-address-space";
import type { ProcessMemorySource } from "./process-memory-views";
import { waitForGroupedChannelCompletion } from "./channel-completion-wait";
import type { DirectGroupMemory } from "../direct/direct-kernel-instance";
import { trapProcessWorker } from "./process-trap";
import type { GroupedWorkerWait32 } from "./worker-channel-ipc";
import { wasmModuleImports } from "./wasm-module-reflection";
import { instantiateOnProcessMemory } from "./instance-memory-size";
import { noteProcessMemoryInstance } from "./wasm-instance-retention";

type SubmitFunction = (channel: number | bigint, flags: number, reserved: number) => number;

/** The kernel's compiled submit modules, one per program memory width. */
export interface SyscallSubmitModules {
  readonly memory32: WebAssembly.Module;
  /** Null on an engine that cannot compile memory64 code, which runs no memory64 program. */
  readonly memory64: WebAssembly.Module | null;
}

/**
 * The smallest module with a memory64 memory: `(module (memory i64 0))`.
 * Limits flag 0x04 selects 64-bit addresses.
 */
const MEMORY64_PROBE = new Uint8Array([
  0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00,
  0x05, 0x03, 0x01, 0x04, 0x00,
]);

/**
 * Compile the kernel's submit modules.
 *
 * WHY: an engine without memory64, such as the JavaScriptCore in Bun, cannot
 * compile the memory64 module and cannot run a memory64 program either, so it
 * gets none. The probe asks the engine about memory64 itself, so a module the
 * engine should accept still fails loudly if it is malformed.
 */
export function compileSyscallSubmitModules(
  memory32: Uint8Array<ArrayBuffer>,
  memory64: Uint8Array<ArrayBuffer>,
): SyscallSubmitModules {
  return {
    memory32: new WebAssembly.Module(memory32),
    memory64: WebAssembly.validate(MEMORY64_PROBE) ? new WebAssembly.Module(memory64) : null,
  };
}

/** The submit modules' own exports handed to programs. */
const submitModuleExports = new WeakSet<object>();

/**
 * Whether `implementation` is a submit module export: Wasm that import
 * routing must pass through unwrapped, to keep the program's call
 * Wasm-to-Wasm. The ordinary module runs no host code; the grouped one runs
 * its channel path in JavaScript, behind the grouped import guard.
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
  /** The compiled submit modules, from the kernel worker. */
  modules: SyscallSubmitModules | undefined;
  /** The program's memory, as its Worker instantiates the program on it. */
  memory: ProcessMemorySource;
  ptrWidth: 4 | 8;
  /** This Worker's in-thread kernel entry, when it has one. */
  direct?: (channel: bigint) => number;
  /** The grouped Worker's runtime, when `memory` is a grouped address space. */
  grouped?: GroupedSubmitBinding;
}

/** What the grouped submit needs of its Worker's `GroupedWorkerRuntime`. */
export interface GroupedSubmitBinding {
  readonly wait32: GroupedWorkerWait32;
  readonly directMemory: DirectGroupMemory;
  readonly bindCheckpointSlot: (table: WebAssembly.Table) => void;
  /** The guard around the program's host imports, which checks for a pause or
   * a stop before and after a call, one that throws included. */
  readonly guardHostFunctions: (functions: Record<string, Function>) => WebAssembly.ModuleImports;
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

/** The function that delivers a request for this Worker's thread. */
export function syscallSubmitFunction(options: SyscallSubmitOptions): WebAssembly.ImportValue {
  const { memory, ptrWidth } = options;
  if (memory instanceof GroupProcessAddressSpace) {
    if (options.grouped === undefined) {
      throw new Error("grouped syscall submit requires its replica-bound translated wait");
    }
    return groupedSubmit(memory, options.grouped, options.direct);
  }
  if (options.modules === undefined) {
    // WHY: every kernel carries both modules and every kernel worker sends
    // them. A Worker without them is a wiring defect, not a reason to run
    // slower.
    throw new Error("the kernel worker sent no syscall submit modules to this Worker");
  }
  const module = ptrWidth === 8 ? options.modules.memory64 : options.modules.memory32;
  if (module === null) {
    throw new Error("this engine cannot compile memory64 code, so it cannot run a memory64 program");
  }
  const heapSafepoints = needsHeapSafepoints();
  const direct = options.direct;
  const hostImports = {
    // [RUNTIME-WORKAROUND: JSC-BLOCKED-WAIT-GC-STARVATION] Only the
    // bounded exports call it; see host/src/program/heap-safepoint.ts.
    [SYSCALL_SUBMIT_HOST_HEAP_SAFEPOINT]: createHeapSafepointImport(),
    // A Wasm function (the direct kernel's trampoline), so the in-thread
    // call stays Wasm-to-Wasm. Only the direct exports call it.
    [SYSCALL_SUBMIT_HOST_DIRECT]: direct ?? ((): number => DIRECT_FALLBACK),
  };
  // [RUNTIME-WORKAROUND: JSC-SHARED-MEMORY-GROW-STALE-INSTANCE-SIZE]
  // The program's other threads may grow the memory meanwhile.
  const instance = instantiateOnProcessMemory(memory, ptrWidth, () => new WebAssembly.Instance(module, {
    env: { memory },
    [SYSCALL_SUBMIT_HOST_MODULE]: hostImports,
  }));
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

/**
 * The in-thread call ended this process (a default signal action). The
 * kernel Worker runs its group exit, and this thread must not run program
 * code again: wait on the idle channel, through the replica's translated
 * wait (which honors pause and stop), until the host retires it, then leave
 * Wasm, as the submit module's park does.
 */
function parkGroupedExited(wait32: GroupedWorkerWait32, status: number): never {
  // [RUNTIME-WORKAROUND: JSC-BLOCKED-WAIT-GC-STARVATION] Bounded waits with
  // a heap safepoint between them, as waitForGroupedChannelCompletion does.
  let bound = HEAP_SAFEPOINT_INTERVAL_NS;
  let heapSafepoint: (() => bigint) | undefined;
  for (;;) {
    const result = wait32(status, CHANNEL_STATUS_IDLE, bound);
    if (result === 1) return trapProcessWorker();
    if (result === 2) bound = (heapSafepoint ??= createHeapSafepointImport())();
    // A spurious wake keeps the thread parked.
  }
}

/** Version 1 defines no flags. */
function invalid(flags: number, reserved: number): boolean {
  return flags !== 0 || reserved !== 0;
}

/**
 * groupsubmit.wat in host/src/direct, assembled (tools/xtask checks the
 * copy).
 */
const GROUPSUBMIT_BASE64 =
  "AGFzbQEAAAABIQZgA39/fwF/YAJ/fwBgAX4Bf2AEf39/fwF+YAF/AGAAAAJFBgFhBGxvYWQAAwFoB2NoYW5uZWwAAAFoBmV4aXRlZAAEAWIEcm9vdAN/AAFiB21heGltdW0DfwABYgdyZXBsaWNhA38AAwQDAgUABAgCcAEBAXAAAAcsBApjaGVja3BvaW50AQAHZW50cmllcwEBCGRlY2xpbmVkAAMGc3VibWl0AAUKaAMEAEEBCwsAIwAjAkEAEQEAC1UCAX4BfxAEAkAgASACcg0AIwAjASAAQQRqQQEQACEDIAP8EAGtWg0AIACtIAOnEQIBIQQgBEUEQBAEQQAPCyAEQQJGBEAgABACAAsLIAAgASACEAELAJ8BBG5hbWUBHgQABGxvYWQBB2NoYW5uZWwCBmV4aXRlZAQEcG9sbAITAQUCAwZudW1iZXIEBmFuc3dlcgMRAQUBAAxvdmVyX2NoYW5uZWwEHAMABnN1Ym1pdAEKY2hlY2twb2ludAIFZW50cnkFFwIAC2NoZWNrcG9pbnRzAQdlbnRyaWVzBxkDAARyb290AQdtYXhpbXVtAgdyZXBsaWNh";
let compiledGroupSubmit: WebAssembly.Module | undefined;
function groupSubmitModule(): WebAssembly.Module {
  return compiledGroupSubmit
    ??= new WebAssembly.Module(Uint8Array.from(atob(GROUPSUBMIT_BASE64), (c) => c.charCodeAt(0)));
}

/**
 * A grouped address space: channel offsets are virtual bytes.
 *
 * With an in-thread kernel (`direct`), the import is groupsubmit.wat's: an
 * offered syscall first runs there, before the request is published, and
 * nothing reaches the kernel Worker or JavaScript. DIRECT_FALLBACK means it
 * did not run and had no side effect; the request then takes the channel,
 * below. Like the submit module (crates/syscall-submit), this is only
 * transport; the kernel decides each call's eligibility.
 */
function groupedSubmit(
  space: GroupProcessAddressSpace,
  binding: GroupedSubmitBinding,
  direct: ((channel: bigint) => number) | undefined,
): SubmitFunction {
  const { wait32 } = binding;
  const overChannel: SubmitFunction = (channel, flags, reserved) => {
    if (invalid(flags, reserved)) return SYSCALL_SUBMIT_INVALID_ARGUMENT;
    // Wasm passes a memory32 address as a signed number.
    const status = (Number(channel) >>> 0) + CH_STATUS;
    space.atomicStoreI32(status, CHANNEL_STATUS_PENDING);
    space.notifyKernelObserverI32(status, 1);
    waitForGroupedChannelCompletion(wait32, status);
    if (space.atomicLoadI32(status) === CHANNEL_STATUS_TEARDOWN) trapProcessWorker();
    return 0;
  };
  if (direct === undefined) return overChannel;
  const exited = (channel: number): void => parkGroupedExited(wait32, (channel >>> 0) + CH_STATUS);
  const { root, replica, maximumPages, access } = binding.directMemory;
  const i32 = (initial: number): WebAssembly.Global => new WebAssembly.Global({ value: "i32", mutable: false }, initial);
  // The guard passes the module's own export through unwrapped, so its two
  // host functions are guarded here.
  const exports = new WebAssembly.Instance(groupSubmitModule(), {
    a: { load: access.load },
    h: binding.guardHostFunctions({ channel: overChannel, exited }),
    b: { root: i32(root), maximum: i32(maximumPages), replica: i32(replica) },
  }).exports as Record<string, WebAssembly.ExportValue>;
  const entries = exports.entries as WebAssembly.Table;
  entries.grow(Math.max(...DIRECT_OFFERED_SYSCALLS) + 1, exports.declined);
  for (const nr of DIRECT_OFFERED_SYSCALLS) entries.set(nr, direct);
  binding.bindCheckpointSlot(exports.checkpoint as WebAssembly.Table);
  const submit = exports.submit as SubmitFunction & object;
  submitModuleExports.add(submit);
  return submit;
}
