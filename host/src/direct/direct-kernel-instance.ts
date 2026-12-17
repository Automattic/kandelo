// Experimental in-thread kernel: the process-Worker side.
//
// A process Worker instantiates the kernel module itself, on the kernel's
// shared memory, installs the stack and TLS block the kernel Worker
// allocated for it, and hands the program the kernel's
// `kernel_direct_syscall` export as a plain Wasm import. Eligible syscalls
// then run in this thread with no JavaScript and no cross-Worker wakeup.
//
// WHY JavaScript: this is host glue that instantiates Wasm modules in a
// Worker, which only the JavaScript host can do (Implementation Language
// Contract). Kernel policy stays in Rust (crates/kernel/src/wasm_api/direct.rs).
//
// The guest never receives the kernel memory or any kernel export other than
// the syscall entry. The kernel reaches this process's memory only through
// the bridge module below, which is bound to this one pid.

import type { DirectKernelAttachment } from "../kernel-worker";
import { DIRECT_DONE, DIRECT_FALLBACK } from "../generated/abi";

/**
 * bridge32.wat in this directory, assembled. It imports the kernel memory
 * and one wasm32 process memory (multi-memory) and implements the kernel's
 * host_proc_read_bytes / host_proc_write_bytes / host_proc_validate_range
 * imports with bounds-checked memory.copy for that pid only.
 * Regenerate: wasm-tools parse host/src/direct/bridge32.wat | base64
 */
const BRIDGE32_BASE64 =
  "AGFzbQEAAAABDwJgAn5/AX9gBH9+f38BfwIoAwFrBm1lbW9yeQIDAYCAAQFwBm1lbW9yeQIDAICABAFiA3BpZAN/AAMFBAABAQEHSwMUaG9zdF9wcm9jX3JlYWRfYnl0ZXMAARVob3N0X3Byb2Nfd3JpdGVfYnl0ZXMAAhhob3N0X3Byb2NfdmFsaWRhdGVfcmFuZ2UAAwp+BA8AIAAgAa18PwGtQhCGWAsnACAAIwBHBEBBcg8LIAEgAxAARQRAQXIPCyACIAGnIAP8CgABQQALJwAgACMARwRAQXIPCyABIAMQAEUEQEFyDwsgAacgAiAD/AoBAEEACxwAIAAjAEcEQEFyDwsgASACEABFBEBBcg8LQQALAHsEbmFtZQEKAQAHaW5yYW5nZQJWBAACAARhZGRyAQNsZW4BBAADcGlkAQRhZGRyAgNkc3QDA2xlbgIEAANwaWQBBGFkZHICA3NyYwMDbGVuAwQAA3BpZAEEYWRkcgIDbGVuAwZhY2Nlc3MGBwIAAWsBAXAHBwEABHNlbGY=";

let bridgeModule: WebAssembly.Module | null = null;

function bridge32(): WebAssembly.Module {
  if (bridgeModule === null) {
    const bytes = Uint8Array.from(atob(BRIDGE32_BASE64), (c) => c.charCodeAt(0));
    bridgeModule = new WebAssembly.Module(bytes);
  }
  return bridgeModule;
}

/** `kernel_direct_self_attach` declined this thread; see `attachDirectKernel`. */
class DirectAttachRefused extends Error {
  constructor(pid: number, tid: number) {
    super(`kernel refused a direct thread for pid ${pid} tid ${tid}`);
  }
}

/** A placeholder for a program whose Worker has no direct kernel. */
export const directSyscallUnavailable = (_chan: bigint): number => DIRECT_FALLBACK;

export interface DirectKernel {
  syscall: (chan: bigint) => number;
  /** Host imports the instance reached that this Worker cannot serve. */
  unsupportedImports: Map<string, number>;
  stat(which: number): number;
  /**
   * After a trap in this Worker: poison the kernel lock if a thread here
   * still holds it (it died inside kernel code). Returns whether it did.
   */
  poisonIfHeld(): boolean;
}

const ENOSYS = 38;
const EFAULT = 14;
const EIO = 5;
/** Largest getrandom fill per call, as in the kernel Worker; Rust loops for the rest. */
const GETRANDOM_MAX_BYTES = 65_536;

/**
 * Prove that `[pointer, pointer + length)` lies inside the kernel memory's
 * current buffer, or return -1. A shared Memory only grows, so the proof
 * stays valid for the synchronous write that follows.
 *
 * WHY local: kernel-scratch.ts holds the kernel Worker's range checks, but it
 * is not in the process-Worker bundle, and every byte of that bundle costs
 * memory in every process. This is the same arithmetic for a wasm32 kernel.
 */
function checkedKernelRange(memory: WebAssembly.Memory, pointer: number, length: number): number {
  const start = pointer >>> 0;
  if (!Number.isInteger(length) || length < 0) return -1;
  return start + length <= memory.buffer.byteLength ? start : -1;
}
const isNode = typeof process !== "undefined" && !!process.versions?.node;

/**
 * trampoline.wat in this directory, assembled. The program imports its
 * `call`; slot 0 of its table starts as a JavaScript attach function and is
 * replaced by the kernel's export once this Worker attaches.
 */
const TRAMPOLINE_BASE64 =
  "AGFzbQEAAAABBgFgAX4BfwILAQFoBWZpcnN0AAADAgEABAUBcAEBAQcQAgV0YWJsZQEABGNhbGwAAQkJAQIAQQALAAEACgsBCQAgAEEAEQAACwAdBG5hbWUBCAEABWZpcnN0BAYBAANzeXMFBAEAAXQ=";
let trampolineModule: WebAssembly.Module | null = null;
function trampoline(): WebAssembly.Module {
  if (trampolineModule === null) {
    trampolineModule = new WebAssembly.Module(Uint8Array.from(atob(TRAMPOLINE_BASE64), (c) => c.charCodeAt(0)));
  }
  return trampolineModule;
}

/**
 * The boot area's layout (`DirectBoot` in crates/kernel/src/wasm_api/direct.rs,
 * repr(C, align(16))): the lock word, padding, a 256-byte TLS block, then a
 * 32 KiB stack. Host code reaches it before the instance has a stack, so it
 * cannot ask kernel code for these offsets.
 */
const BOOT_LOCK_OFFSET = 0;
const BOOT_TLS_OFFSET = 16;
const BOOT_STACK_TOP_OFFSET = 16 + 256 + 32 * 1024;
const env = (name: string): string | undefined => (isNode ? process.env[name] : undefined);

/**
 * The program's `kernel.kernel_direct_syscall` import for a Worker that may
 * run direct syscalls. Returns null (the program keeps the channel path) for
 * configurations the prototype does not serve: wasm64 processes and grouped
 * address spaces.
 *
 * Nothing is instantiated until the process makes its Nth eligible syscall
 * (KANDELO_DIRECT_ATTACH_AFTER on Node, default 1): a process that never
 * makes one pays for neither a kernel instance nor kernel-memory stack and
 * scratch. Attach builds the guest-memory bridge and the kernel instance,
 * borrows the kernel's boot stack to create this thread's descriptor, moves
 * the instance to its own stack and TLS, and points the trampoline at the
 * kernel's export.
 */
export function attachDirectKernel(
  attachment: DirectKernelAttachment | undefined,
  processMemory: WebAssembly.Memory | unknown,
  ptrWidth: 4 | 8,
): DirectKernel | null {
  if (!attachment || ptrWidth !== 4 || !(processMemory instanceof WebAssembly.Memory)) return null;
  const attachAfter = Math.max(1, Number(env("KANDELO_DIRECT_ATTACH_AFTER") ?? 1));
  const unsupportedImports = new Map<string, number>();
  let kernel: Record<string, unknown> | null = null;
  let failed = false;
  let firstCalls = 0;
  let table!: WebAssembly.Table;
  let debug: ((chan: bigint) => number) | null = null;
  const first = (chan: bigint): number => {
    // Debug mode keeps this JavaScript entry installed and forwards (a
    // table holds only Wasm functions); otherwise this runs until attach.
    if (debug) return debug(chan);
    if (failed || ++firstCalls < attachAfter) return DIRECT_FALLBACK;
    try {
      kernel = instantiateAndAttach(attachment, processMemory, unsupportedImports);
    } catch (error) {
      failed = true;
      // The kernel refuses a thread that is no longer a live task of the
      // current image (it exited, or exec replaced the image): the channel
      // answers it. Anything else is a real attach failure.
      if (!(error instanceof DirectAttachRefused)) {
        console.error(`direct kernel attach failed for pid ${attachment.pid}; using the channel`, error);
      }
      return DIRECT_FALLBACK;
    }
    const syscall = kernel.kernel_direct_syscall as (chan: bigint) => number;
    if (env("KANDELO_DIRECT_DEBUG") === "1") {
      debug = debugSyscall(syscall, processMemory, attachment.pid, unsupportedImports);
      return debug(chan);
    }
    table.set(0, syscall as unknown as WebAssembly.ExportValue);
    return syscall(chan);
  };
  const exports = new WebAssembly.Instance(trampoline(), { h: { first } }).exports as Record<string, unknown>;
  table = exports.table as WebAssembly.Table;
  return {
    syscall: exports.call as (chan: bigint) => number,
    unsupportedImports,
    stat: (which: number) => (kernel ? (kernel.kernel_direct_stat as (w: number) => number)(which) : 0),
    poisonIfHeld: () =>
      kernel !== null && (kernel.kernel_direct_poison_if_held as (booting: number) => number)(0) === 1,
  };
}

function instantiateAndAttach(
  attachment: DirectKernelAttachment,
  processMemory: WebAssembly.Memory,
  unsupportedImports: Map<string, number>,
): Record<string, unknown> {
  const { module, memory, pid, tid, owner, imports, clock } = attachment;
  const bridge = new WebAssembly.Instance(bridge32(), {
    k: { memory },
    p: { memory: processMemory },
    b: { pid: new WebAssembly.Global({ value: "i32", mutable: false }, pid) },
  }).exports as Record<string, WebAssembly.ExportValue>;

  const realMinusMono = BigInt(clock.realtimeMinusMonotonicNs);
  const monotonicNs = isNode
    ? (): bigint => process.hrtime.bigint()
    : (): bigint => BigInt(Math.round((performance.timeOrigin + performance.now() - clock.timeOrigin) * 1e6));
  const served: Record<string, WebAssembly.ExportValue | ((...args: never[]) => unknown)> = {
    host_proc_read_bytes: bridge.host_proc_read_bytes,
    host_proc_write_bytes: bridge.host_proc_write_bytes,
    host_proc_validate_range: bridge.host_proc_validate_range,
    host_is_thread_worker: () => 0,
    // A process Worker is never provably quiescent while it runs syscalls
    // itself, so shared-mapping proofs fall back to the conservative path.
    host_proc_quiescent_epoch: () => -1n,
    host_clock_gettime: (clockId: number, secPtr: number, nsecPtr: number): number => {
      let ns: bigint;
      if (clockId === 1 || clockId === 7) ns = monotonicNs();
      else if (clockId === 0) ns = monotonicNs() + realMinusMono;
      else return -ENOSYS; // CPU clocks are host-accounted; eligibility refuses them
      // Prove both destinations before writing either, as the kernel Worker
      // does: a bad pointer is EFAULT, never a throw with the lock held.
      const sec = checkedKernelRange(memory, secPtr, 8);
      const nsec = checkedKernelRange(memory, nsecPtr, 8);
      if (sec < 0 || nsec < 0) return -EFAULT;
      const view = new DataView(memory.buffer);
      view.setBigInt64(sec, ns / 1_000_000_000n, true);
      view.setBigInt64(nsec, ns % 1_000_000_000n, true);
      return 0;
    },
    host_getrandom: (ptr: number, len: number): number => {
      const count = Math.min(len >>> 0, GETRANDOM_MAX_BYTES);
      if (count === 0) return 0;
      const start = checkedKernelRange(memory, ptr, count);
      if (start < 0) return -EFAULT;
      const provider = globalThis.crypto;
      if (!provider || typeof provider.getRandomValues !== "function") return -ENOSYS;
      // Fill a private buffer first (getRandomValues refuses shared views in
      // some engines), and publish only after the fill succeeds, so a failed
      // provider never leaves partial bytes in kernel memory.
      const bytes = new Uint8Array(count);
      try {
        provider.getRandomValues(bytes);
      } catch {
        return -EIO; // as the kernel Worker maps a provider failure
      }
      new Uint8Array(memory.buffer, start, count).set(bytes);
      return count;
    },
    host_kernel_wake: () => {
      unsupportedImports.set("host_kernel_wake", (unsupportedImports.get("host_kernel_wake") ?? 0) + 1);
    },
  };
  const envImports: Record<string, WebAssembly.ImportValue> = {};
  for (const imp of imports) {
    if (imp.module !== "env") continue;
    if (imp.kind === "memory") { envImports[imp.name] = memory; continue; }
    if (imp.kind !== "function") continue;
    const own = served[imp.name];
    if (own !== undefined) { envImports[imp.name] = own as WebAssembly.ImportValue; continue; }
    // Everything else belongs to the kernel Worker (host files, sockets,
    // timers, framebuffer...). The direct entry's eligibility keeps calls
    // away from these; reaching one is a prototype gap, so record it and
    // answer ENOSYS rather than trap while the kernel lock is held.
    const name = imp.name;
    const i64 = imp.result === 0x7e;
    envImports[name] = () => {
      unsupportedImports.set(name, (unsupportedImports.get(name) ?? 0) + 1);
      return imp.result === 0 ? undefined : i64 ? BigInt(-ENOSYS) : -ENOSYS;
    };
  }
  const kernel = new WebAssembly.Instance(module, { env: envImports }).exports as Record<string, unknown>;
  const stackPointer = kernel.__stack_pointer as WebAssembly.Global;
  const initTls = kernel.__wasm_init_tls as (p: number) => void;
  const tlsSize = Number((kernel.__tls_size as WebAssembly.Global | undefined)?.value ?? 0);
  const tlsAlign = Number((kernel.__tls_align as WebAssembly.Global | undefined)?.value ?? 1);
  const boot = Number((kernel.KANDELO_DIRECT_BOOT as WebAssembly.Global).value);
  const lockAddress = checkedKernelRange(memory, boot + BOOT_LOCK_OFFSET, 4);
  if (lockAddress < 0 || lockAddress % 4 !== 0) throw new Error("kernel direct boot area is outside kernel memory");
  const words = new Int32Array(memory.buffer);
  const lock = lockAddress >>> 2;
  // Until the instance has a stack of its own it must not run kernel code
  // on its linker-assigned stack, which belongs to the kernel Worker. Take
  // the boot area, which only one booting instance uses at a time.
  while (Atomics.compareExchange(words, lock, 0, 1) !== 0) Atomics.wait(words, lock, 1, 1);
  let desc = 0;
  let attached = false;
  try {
    stackPointer.value = boot + BOOT_STACK_TOP_OFFSET;
    if (tlsSize !== 0) initTls(boot + BOOT_TLS_OFFSET);
    desc = (kernel.kernel_direct_self_attach as
      (s: number, ts: number, ta: number, pid: number, tid: number, owner: number) => number)(
      directStackBytes(), tlsSize, tlsAlign, pid, tid, owner);
    if (desc === 0) throw new DirectAttachRefused(pid, tid);
    stackPointer.value = (kernel.kernel_direct_thread_stack_top as (d: number) => number)(desc);
    const tls = (kernel.kernel_direct_thread_tls_block as (d: number) => number)(desc);
    if (tls !== 0) initTls(tls);
    attached = true;
  } finally {
    // A trap while attaching may leave the kernel lock held by the boot
    // owner; poison it rather than let every other entry wait forever.
    if (!attached) (kernel.kernel_direct_poison_if_held as (booting: number) => number)(1);
    Atomics.store(words, lock, 0);
    Atomics.notify(words, lock, 1);
  }
  (kernel.kernel_direct_attach as (d: number) => number)(desc);
  return kernel;
}

/**
 * Each in-thread kernel instance's own shadow stack (KANDELO_DIRECT_STACK_KIB).
 * It carries only the kernel lock, the sleep and the guest copies; everything
 * that runs with the lock held uses the kernel's shared 1 MiB stack.
 * Measured high-water: 152 bytes.
 */
function directStackBytes(): number {
  return Math.max(4, Number(env("KANDELO_DIRECT_STACK_KIB") ?? 4)) * 1024;
}

function debugSyscall(
  direct: (chan: bigint) => number,
  processMemory: WebAssembly.Memory,
  pid: number,
  unsupportedImports: Map<string, number>,
): (chan: bigint) => number {
  // Diagnostics: report which syscalls the direct entry refuses, and which
  // Worker-only host imports it reached. Adds a JS hop per call.
  const seen = new Map<number, number>();
  let calls = 0;
  return (chan: bigint): number => {
    const view = new DataView(processMemory.buffer);
    const nr = view.getInt32(Number(chan) + 4, true);
    const before = [...unsupportedImports.values()].reduce((a, b) => a + b, 0);
    const result = direct(chan);
    calls++;
    const after = [...unsupportedImports.values()].reduce((a, b) => a + b, 0);
    if (after !== before) {
      console.error(`[direct pid=${pid}] syscall ${nr} reached Worker-only host imports: ${JSON.stringify([...unsupportedImports])}`);
    }
    const key = result === DIRECT_DONE ? -1000 - nr : nr;
    const count = (seen.get(key) ?? 0) + 1;
    seen.set(key, count);
    if (result === DIRECT_DONE && count <= 2) {
      const v = new DataView(processMemory.buffer);
      console.error(`[direct pid=${pid}] syscall ${nr} ok: ret=${v.getBigInt64(Number(chan) + 56, true)} errno=${v.getInt32(Number(chan) + 64, true)}`);
    } else if (result !== DIRECT_DONE && (count === 1 || count % 1000 === 0)) {
      console.error(`[direct pid=${pid}] syscall ${nr} -> ${result} (x${count}); calls=${calls}`);
    }
    return result;
  };
}
