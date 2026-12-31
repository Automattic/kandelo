// In-thread kernel: the process-Worker side.
//
// A process Worker instantiates the kernel module itself, on the kernel's
// shared memory, installs the stack and TLS block the kernel Worker
// allocated for it, and hands the syscall submit module
// (host/src/program/syscall-submit.ts) the kernel's `kernel_direct_syscall` export as
// a plain Wasm import. Eligible syscalls then run in this thread with no
// JavaScript and no cross-Worker wakeup.
//
// WHY JavaScript: this is host glue that instantiates Wasm modules in a
// Worker, which only the JavaScript host can do (Implementation Language
// Contract). Kernel policy stays in Rust (crates/kernel/src/wasm_api/direct.rs).
//
// The guest never receives the kernel memory or any kernel export other than
// the syscall entry. The kernel reaches this process's memory only through
// the bridge module below, which is bound to this one pid.

import type { directoryImports, LentKernelMemory } from "../program/directory-imports";
import type { DirectKernelAttachment, DirectKernelPreparation } from "./direct-workers";
import type { HostMountRoot } from "../vfs/host-lookups";
import { DIRECT_DONE, DIRECT_FALLBACK } from "../generated/abi";
import { synchronizeReceivedSharedWasmMemory } from "../program/shared-wasm-memory-growth";
import { realtimeClockReader } from "../vfs/time";
import { noteKernelMemoryInstance } from "../program/wasm-instance-retention";
import { createHeapSafepointImport } from "../program/heap-safepoint";
import { isJavaScriptCoreRuntime, isJavaScriptCoreUserAgent } from "../shared/user-agent";
import { hasMultiMemory, scriptGuestBridge, scriptProcSlots, type ProcSlots } from "./script-bridge";

// [RUNTIME-WORKAROUND: JSC-SHARED-MEMORY-GROW-INSTANCE-TEARDOWN] On
// JavaScriptCore builds without WebKit 2bde8cfd8ecd, an instance records its
// memory's size before it registers on the memory, so a grow in between
// leaves it with a stale, smaller size. Instantiating on the kernel memory
// therefore counts itself in the kernel's grow gate, and the kernel's one
// growth path (crates/kernel/src/memory_grow.rs) waits for the count to
// drop. Other engines need no gate and do not count themselves.
//
// WHY Bun does not count itself, although its engine is JavaScriptCore: the
// Node host may terminate() a Worker at any point, and one ended while
// counted would block every later grow. The browser host ends a Worker only
// after its drain. Bun checks the memory's size around the instantiation and
// creates the instance again after a grow, as for process memory
// (program/instance-memory-size.ts, which explains why the check is complete). The
// kernel module's start function only finds that its memory is initialized,
// so it may run again; the bridge has none.
const GROW_GATE_GROWING = 1 << 31;
const gateInstantiations = isJavaScriptCoreUserAgent(
  (globalThis as { navigator?: { userAgent?: string } }).navigator?.userAgent,
);
const repeatInstantiations = !gateInstantiations && isJavaScriptCoreRuntime(
  (globalThis as { navigator?: { userAgent?: string } }).navigator?.userAgent,
);

/** 1 in JavaScriptCore, whose Workers have little stack (`kernel_direct_reserve_stack`). */
const SMALL_STACK = gateInstantiations || repeatInstantiations ? 1 : 0;

/**
 * Call this once for each kernel memory that arrives in a message, before any
 * use. Attaching allocates in memory that another Worker may just have added.
 */
export function synchronizeReceivedKernelMemory(memory: WebAssembly.Memory): void {
  // JavaScriptCore keeps grows and new instances apart with the gate below.
  if (!gateInstantiations) synchronizeReceivedSharedWasmMemory(memory, 4);
}

export function instantiateOnKernelMemory(
  memory: WebAssembly.Memory,
  growGate: number,
  create: () => WebAssembly.Instance,
): WebAssembly.Instance {
  // [RUNTIME-WORKAROUND: JSC-SHARED-MEMORY-GROW-STALE-INSTANCE-SIZE]
  if (repeatInstantiations) {
    const livePages = (): number => memory.grow(0);
    for (;;) {
      const before = livePages();
      const instance = create();
      if (livePages() === before) return instance;
    }
  }
  if (!gateInstantiations) return create();
  const word = new Int32Array(memory.buffer, growGate, 1);
  for (;;) {
    const state = Atomics.load(word, 0);
    // A grow is in progress: wait for the kernel to open the gate.
    if ((state & GROW_GATE_GROWING) !== 0) { Atomics.wait(word, 0, state); continue; }
    if (Atomics.compareExchange(word, 0, state, state + 1) === state) break;
  }
  try {
    return create();
  } finally {
    Atomics.sub(word, 0, 1);
    Atomics.notify(word, 0);
  }
}

/**
 * bridge32.wat in this directory, assembled. It imports the kernel memory
 * and one wasm32 process memory (multi-memory) and implements the kernel's
 * host_proc_read_bytes / host_proc_write_bytes / host_proc_validate_range
 * imports with bounds-checked memory.copy for that pid only.
 * Regenerate: wasm-tools parse host/src/direct/bridge32.wat | base64
 */
const BRIDGE32_BASE64 =
  "AGFzbQEAAAABDwJgAn5/AX9gBH9+f38BfwIoAwFrBm1lbW9yeQIDAYCAAQFwBm1lbW9yeQIDAICABAFiA3BpZAN/AAMFBAABAQEHSwMUaG9zdF9wcm9jX3JlYWRfYnl0ZXMAARVob3N0X3Byb2Nfd3JpdGVfYnl0ZXMAAhhob3N0X3Byb2NfdmFsaWRhdGVfcmFuZ2UAAwqKAQQbAQF+PwGtQhCGIQIgACACWCABrSACIAB9WHELJwAgACMARwRAQXIPCyABIAMQAEUEQEFyDwsgAiABpyAD/AoAAUEACycAIAAjAEcEQEFyDwsgASADEABFBEBBcg8LIAGnIAIgA/wKAQBBAAscACAAIwBHBEBBcg8LIAEgAhAARQRAQXIPC0EACwCBAQRuYW1lAQoBAAdpbnJhbmdlAlwEAAMABGFkZHIBA2xlbgIEc2l6ZQEEAANwaWQBBGFkZHICA2RzdAMDbGVuAgQAA3BpZAEEYWRkcgIDc3JjAwNsZW4DBAADcGlkAQRhZGRyAgNsZW4DBmFjY2VzcwYHAgABawEBcAcHAQAEc2VsZg==";

let bridgeModule: WebAssembly.Module | null = null;

function bridge32(): WebAssembly.Module {
  if (bridgeModule === null) {
    const bytes = Uint8Array.from(atob(BRIDGE32_BASE64), (c) => c.charCodeAt(0));
    bridgeModule = new WebAssembly.Module(bytes);
  }
  return bridgeModule;
}

/** bridge64.wat in this directory, assembled: bridge32's counterpart for a wasm64 process. */
const BRIDGE64_BASE64 =
  "AGFzbQEAAAABDwJgAn5/AX9gBH9+f38BfwIoAwFrBm1lbW9yeQIDAYCAAQFwBm1lbW9yeQIHAICABAFiA3BpZAN/AAMFBAABAQEHSwMUaG9zdF9wcm9jX3JlYWRfYnl0ZXMAARVob3N0X3Byb2Nfd3JpdGVfYnl0ZXMAAhhob3N0X3Byb2NfdmFsaWRhdGVfcmFuZ2UAAwqHAQQaAQF+PwFCEIYhAiAAIAJYIAGtIAIgAH1YcQsmACAAIwBHBEBBcg8LIAEgAxAARQRAQXIPCyACIAEgA/wKAAFBAAsmACAAIwBHBEBBcg8LIAEgAxAARQRAQXIPCyABIAIgA/wKAQBBAAscACAAIwBHBEBBcg8LIAEgAhAARQRAQXIPC0EACwCBAQRuYW1lAQoBAAdpbnJhbmdlAlwEAAMABGFkZHIBA2xlbgIEc2l6ZQEEAANwaWQBBGFkZHICA2RzdAMDbGVuAgQAA3BpZAEEYWRkcgIDc3JjAwNsZW4DBAADcGlkAQRhZGRyAgNsZW4DBmFjY2VzcwYHAgABawEBcAcHAQAEc2VsZg==";

const bridge64 = (): WebAssembly.Module =>
  new WebAssembly.Module(Uint8Array.from(atob(BRIDGE64_BASE64), (c) => c.charCodeAt(0)));

/**
 * groupbridge32.wat in this directory, assembled (tools/xtask checks the
 * copy): bridge32's counterpart for a process in a shared-memory group.
 */
const GROUPBRIDGE32_BASE64 =
  "AGFzbQEAAAABPghgBH9+f38Bf2AEf39+fgF/YAV/f35+fwF/YAV/f35+fwF+YAJ/fgF/YAN/f38Bf2ABfwF/YAV/fn9/fwF/AoQBCwFrBm1lbW9yeQIDAYCAAQFnBm1lbW9yeQIDAICABAFhBGxpdmUAAQFhBWNoZWNrAAIBYQRzcGFuAAMBYgNwaWQDfwABYgRyb290A38AAWIHbWF4aW11bQN/AAFiB3JlcGxpY2EDfwABYgZzZXJpYWwDfgABYgpnZW5lcmF0aW9uA34AAwgHBAUGBwAAAAdLAxRob3N0X3Byb2NfcmVhZF9ieXRlcwAHFWhvc3RfcHJvY193cml0ZV9ieXRlcwAIGGhvc3RfcHJvY192YWxpZGF0ZV9yYW5nZQAJCvMCBycAIAAjAEcEQEEADwsgAUL/////D1YEQEEADwsjASMDIwQjBRAARQsQACAArSABrXwgAq1CEIZYCw0AQYBgQXIgAEF6RhsL0AECAX4DfyAAIAEQA0UEQEFyDwsgAiADPwAQBEUEQEFyDwsjASMCIAEgA60gBBACIQUgA0UgBUIgiCADrVJyBEAjASMCIAEgA60gBBABIQggCARAIAgQBQ8LCwJAA0AgA0UNASAFQiCIpyEGIAWnIQcgBkUgByAGPwEQBEVyBEBBcg8LIARBAUYEQCACIAcgBvwKAAEFIAcgAiAG/AoBAAsgASAGrXwhASACIAZqIQIgAyAGayEDIANFDQEjASMCIAEgA60gBBACIQUMAAsLQQALDgAgACABIAIgA0EBEAYLDgAgACABIAIgA0ECEAYLOgEBfyADQQFrQQFLBEBBag8LIAAgARADRQRAQXIPCyMBIwIgASACrSADEAEhBCAEBEAgBBAFDwtBAAsAggIEbmFtZQEyBwAEbGl2ZQEFY2hlY2sCBHNwYW4DBXJlYWR5BAZ3aXRoaW4FB3JlZnVzYWwGBGNvcHkCbwUDAgADcGlkAQRhZGRyBAMAAmF0AQNsZW4CBXBhZ2VzBQEABWZhdWx0BgkAA3BpZAEEYWRkcgICYXQDA2xlbgQGcmlnaHRzBQVmb3VuZAYFY291bnQHCHBoeXNpY2FsCAVmYXVsdAkBBAVmYXVsdAMPAQYCBARkb25lBQRuZXh0BAcBAARwcm9jBgcCAAFrAQFnBzMGAARzZWxmAQRyb290AgdtYXhpbXVtAwdyZXBsaWNhBAZzZXJpYWwFCmdlbmVyYXRpb24=";

let groupBridgeModule: WebAssembly.Module | null = null;

function groupBridge32(): WebAssembly.Module {
  if (groupBridgeModule === null) {
    groupBridgeModule = new WebAssembly.Module(Uint8Array.from(atob(GROUPBRIDGE32_BASE64), (c) => c.charCodeAt(0)));
  }
  return groupBridgeModule;
}

/** `kernel_direct_self_attach` declined this thread; see `attachDirectKernel`. */
class DirectAttachRefused extends Error {
  constructor(pid: number, tid: number) {
    super(`kernel refused a direct thread for pid ${pid} tid ${tid}`);
  }
}

/**
 * A grouped Worker's guest memory. Its addresses are virtual, so the bridge
 * (groupbridge32.wat) reaches the group's one physical memory only through
 * `access`: the SDK access module's exports, built from
 * crates/shared/src/group_access.rs, which `GroupProcessAddressSpace` uses
 * too. The rest names the page table and the control block of exactly this
 * task's image. A structural type, so this file needs no group modules.
 */
export interface DirectGroupMemory {
  readonly memory: WebAssembly.Memory;
  readonly root: number;
  readonly maximumPages: number;
  readonly replica: number;
  readonly serial: bigint;
  readonly generation: bigint;
  readonly access: { readonly live: Function; readonly check: Function; readonly span: Function; readonly load: Function };
}

/** Guest memory an in-thread kernel serves: a process's own Memory or a group's. */
type DirectGuestMemory = WebAssembly.Memory | DirectGroupMemory;

function isGroupMemory(value: unknown): value is DirectGroupMemory {
  const group = value as Partial<DirectGroupMemory> | null;
  return typeof group === "object" && group !== null && !(group instanceof WebAssembly.Memory)
    && group.memory instanceof WebAssembly.Memory && typeof group.access?.span === "function";
}

/** The kernel's `kernel_fork_core_*` exports (crates/kernel/src/wasm_api/fork_core.rs). */
export type ForkCoreCall =
  | "open" | "add_module" | "remove_module" | "begin" | "step" | "reserve_record" | "commit_record" | "find_record"
  | "next_record" | "take_records" | "release_records" | "mark_table" | "changed_pages" | "changed_page"
  | "saves_table" | "set_saves_table" | "share_table" | "reserve_frame" | "commit_frame" | "read_frames"
  | "next_frame" | "replay_frame" | "prefix_bytes" | "exhausted" | "records" | "add_reference" | "reference"
  | "begin_list" | "append_to_list" | "finish_list" | "in_list" | "has_layouts" | "add_layouts" | "define_object"
  | "value_bytes" | "load_object" | "define_exception" | "load_exception" | "exception_index" | "take_scratch"
  | "give_back_scratch" | "scratch_bytes" | "open_references" | "make_reference";

/** What a program's side of fork may do with this thread's instance of the kernel. */
export interface ThreadKernel {
  call(name: ForkCoreCall, ...values: (number | bigint)[]): number | bigint;
  /** A copy of bytes in kernel memory that the kernel gave the address of. */
  read(address: number, bytes: number): Uint8Array<ArrayBuffer>;
}

/**
 * How the kernel maps memory in this process: a system call of this thread on
 * its channel, which every process can make. Each throws an error with an
 * `errno` if it fails.
 */
export interface GuestMappings {
  map(bytes: number): number;
  unmap(address: number, bytes: number): void;
  /** Give the process pages of its own in this range where it still shares
   * some with a `fork` relative. Only a memory group shares any. */
  makePrivate(address: number, bytes: number): void;
}

export interface DirectKernel {
  /** Runs a system call here. Undefined if this process sends all of them to the kernel Worker. */
  syscall: ((chan: bigint) => number) | undefined;
  /** Attach now, if no system call did. Throws if the kernel refuses this thread. */
  kernel(): ThreadKernel;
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
const ENOMEM = 12;
/** Largest getrandom fill per call, as in the kernel Worker; Rust loops for the rest. */
const GETRANDOM_MAX_BYTES = 65_536;

/**
 * Prove that `[pointer, pointer + length)` lies inside the kernel memory's
 * current buffer, or return -1. A shared Memory only grows, so the proof
 * stays valid for the synchronous write that follows.
 *
 * WHY local: kernel/scratch.ts holds the kernel Worker's range checks, but it
 * is not in the process-Worker bundle, and every byte of that bundle costs
 * memory in every process. This is the same arithmetic for a wasm32 kernel.
 */
function checkedKernelRange(memory: WebAssembly.Memory, pointer: number, length: number): number {
  const start = pointer >>> 0;
  if (!Number.isInteger(length) || length < 0) return -1;
  return start + length <= memory.buffer.byteLength ? start : -1;
}

function copyKernelBytes(memory: WebAssembly.Memory, address: number, bytes: number): Uint8Array<ArrayBuffer> {
  const start = checkedKernelRange(memory, address, bytes);
  if (start < 0) throw new Error("the kernel gave an address outside its memory");
  return new Uint8Array(memory.buffer, start, bytes).slice();
}
const isNode = typeof process !== "undefined" && !!process.versions?.node;

/** The kernel imports that find and change names in host directories and use files there. */
export interface HostLookupImports extends ReturnType<typeof directoryImports<number>> {
  host_openat(dir: bigint, name: number, nameLength: number, flags: number, mode: number): bigint;
  host_close(handle: bigint): number;
  host_pread(handle: bigint, buffer: number, length: number, offsetLow: number, offsetHigh: number): number;
  host_pwrite(handle: bigint, buffer: number, length: number, offsetLow: number, offsetHigh: number): number;
  host_fstat(handle: bigint, stat: number): number;
  host_fchmod(handle: bigint, mode: number): number;
  host_ftruncate(handle: bigint, length: bigint): number;
}
type HostLookupImportsFactory = (
  kernel: LentKernelMemory<number>, roots: readonly HostMountRoot[], openFiles?: SharedArrayBuffer) => HostLookupImports;
let hostLookupImports: HostLookupImportsFactory | null = null;

/**
 * Let this Worker's in-thread kernel use host directories.
 * WHY a call: the Node Worker entry makes it, so that the browser's bundle
 * contains nothing of it.
 */
export function serveHostLookups(imports: HostLookupImportsFactory): void {
  hostLookupImports = imports;
}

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
 * procslots.wat in this directory, assembled (tools/xtask checks the copy).
 * The kernel instance imports its host_proc_* functions from it; attach
 * fills its table with this process's bridge32 or groupbridge32 exports.
 */
const PROCSLOTS_BASE64 =
  "AGFzbQEAAAABCQFgBH9+f38BfwMEAwAAAAQFAXABAwMHUwQFdGFibGUBABRob3N0X3Byb2NfcmVhZF9ieXRlcwAAFWhvc3RfcHJvY193cml0ZV9ieXRlcwABGGhvc3RfcHJvY192YWxpZGF0ZV9yYW5nZQACCjEDDwAgACABIAIgA0EAEQAACw8AIAAgASACIANBAREAAAsPACAAIAEgAiADQQIRAAALABQEbmFtZQQHAQAEcHJvYwUEAQABdA==";
let procSlotsModule: WebAssembly.Module | null = null;
function procSlots(): WebAssembly.Module {
  if (procSlotsModule === null) {
    procSlotsModule = new WebAssembly.Module(Uint8Array.from(atob(PROCSLOTS_BASE64), (c) => c.charCodeAt(0)));
  }
  return procSlotsModule;
}

/**
 * The boot area's layout (`DirectBoot` in crates/kernel/src/wasm_api/direct.rs,
 * repr(C, align(16))): the lock word, which holds 0 or the owner id of the
 * Worker that has the area, padding, a 256-byte TLS block, then a
 * 32 KiB stack. Host code reaches it before the instance has a stack, so it
 * cannot ask kernel code for these offsets.
 */
export const BOOT_LOCK_OFFSET = 0;
const BOOT_TLS_OFFSET = 16;
const BOOT_STACK_TOP_OFFSET = 16 + 256 + 32 * 1024;
/**
 * What the kernel wants unmapped in this process. `ThreadKernel.call` does it
 * once the kernel's call returned.
 *
 * WHY not at once: a child gives back its saved stack while it stands on it,
 * often in the last frames that the engine's stack holds. The system call from
 * inside the kernel would then need the most stack of all of fork, and a child
 * would fail where its parent did not.
 */
const toUnmap: [address: number, bytes: number][] = [];
const env = (name: string): string | undefined => (isNode ? process.env[name] : undefined);

/**
 * Test-only fault boundary (Node, KANDELO_TEST_DIRECT_EXIT_HOLDING_LOCK=1):
 * a direct clock_gettime ends its Worker outright, with no trap handler,
 * while it holds the kernel lock and the kernel Worker sleeps waiting for
 * it. host/test/worker-supervisor-dead-holder.test.ts checks that the
 * machine then fails naming the process instead of hanging.
 */
const exitHoldingLock = env("KANDELO_TEST_DIRECT_EXIT_HOLDING_LOCK") === "1";
function exitWhileHoldingLock(kernel: Record<string, unknown>, memory: WebAssembly.Memory): void {
  const word = new Int32Array(memory.buffer, (kernel.kernel_direct_bkl_addr as () => number)(), 1);
  // The waiters bit: the kernel Worker spun out and sleeps on the lock.
  while ((Atomics.load(word, 0) & 0x8000_0000) === 0) Atomics.wait(word, 0, Atomics.load(word, 0), 1);
  process.exit(70);
}

/**
 * Test-only fault boundary (KANDELO_TEST_DIRECT_HOLD_BOOT_AREA): the first
 * Worker of a machine to take the boot area says so, and keeps it until
 * somebody waits for it. With "exit" (Node) it ends its Worker there instead.
 * host/test/worker-supervisor-boot-area.test.ts checks that later programs
 * still attach.
 */
const holdBootArea = env("KANDELO_TEST_DIRECT_HOLD_BOOT_AREA");
function keepBootArea(words: Int32Array, lock: number): void {
  const first = lock + 3; // Padding of the boot area.
  if (Atomics.exchange(words, first, 1) !== 0) return;
  if (holdBootArea === "exit") process.exit(70);
  new BroadcastChannel("kandelo-test-boot-area").postMessage("held");
  // `notify` says how many waited.
  while (Atomics.notify(words, lock) === 0) Atomics.wait(words, first, 1, 1);
}

/**
 * This Worker's own instance of the kernel. Its system call entry is for the
 * submit module; a wasm64 process, one whose machine keeps system calls in
 * the kernel Worker, and one in an engine without multi-memory get none, but
 * fork with the kernel's help all the same. A grouped Worker passes its `DirectGroupMemory` instead of a Memory.
 *
 * Nothing is attached until something needs it: `kernel()`, or the Worker's
 * Nth eligible syscall (KANDELO_DIRECT_ATTACH_AFTER on Node, default 1). A
 * Worker that needs neither uses no kernel-memory stack and scratch. Attach
 * takes the kernel instance this Worker prepared while it waited as a spare
 * (`prepareDirectKernel`), or instantiates one, binds it to this process's
 * memory through the guest-memory bridge, borrows the kernel's boot stack to
 * create this thread's descriptor, moves the instance to its own stack and
 * TLS, and points the trampoline at the kernel's export.
 */
export function attachDirectKernel(
  attachment: DirectKernelAttachment | undefined,
  processMemory: DirectGuestMemory | unknown,
  ptrWidth: 4 | 8,
  mappings: GuestMappings,
): DirectKernel | null {
  if (!attachment || !(processMemory instanceof WebAssembly.Memory || isGroupMemory(processMemory))) {
    // This process will not attach: let a prepared instance go.
    prepared = null;
    return null;
  }
  const attachAfter = Math.max(1, Number(env("KANDELO_DIRECT_ATTACH_AFTER") ?? 1));
  const unsupportedImports = new Map<string, number>();
  let kernel: Record<string, unknown> | null = null;
  const attach = (): void => {
    if (kernel === null) {
      kernel = instantiateAndAttach(attachment, processMemory, ptrWidth, mappings, unsupportedImports);
    }
  };
  let failed = false;
  let firstCalls = 0;
  let table!: WebAssembly.Table;
  let debug: ((chan: bigint) => number) | null = null;
  const first = (chan: bigint): number => {
    // Debug mode keeps this JavaScript entry installed and forwards (a
    // table holds only Wasm functions); otherwise this runs until attach.
    if (debug) return debug(chan);
    if (failed || (kernel === null && ++firstCalls < attachAfter)) return DIRECT_FALLBACK;
    try {
      attach();
      // Fork code may have attached this thread before, with more of the stack left.
      (kernel!.kernel_direct_reserve_stack as (small: number) => void)(SMALL_STACK);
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
    const syscall = kernel!.kernel_direct_syscall as (chan: bigint) => number;
    // The debug wrapper reads the channel from flat process memory.
    if (env("KANDELO_DIRECT_DEBUG") === "1" && processMemory instanceof WebAssembly.Memory) {
      debug = debugSyscall(syscall, processMemory, attachment.pid, unsupportedImports);
      return debug(chan);
    }
    table.set(0, syscall as unknown as WebAssembly.ExportValue);
    return syscall(chan);
  };
  let entry: DirectKernel["syscall"];
  if (attachment.syscalls && ptrWidth === 4 && hasMultiMemory()) {
    const exports = new WebAssembly.Instance(trampoline(), { h: { first } }).exports as Record<string, unknown>;
    table = exports.table as WebAssembly.Table;
    entry = exports.call as (chan: bigint) => number;
  }
  return {
    syscall: entry,
    kernel: () => {
      attach();
      const exports = kernel!;
      return {
        call: (name, ...values) => {
          const result = (exports[`kernel_fork_core_${name}`] as (...values: (number | bigint)[]) => number | bigint)(...values);
          for (let next = toUnmap.pop(); next; next = toUnmap.pop()) mappings.unmap(...next);
          return result;
        },
        read: (address, bytes) => copyKernelBytes(attachment.memory, address, bytes),
      };
    },
    unsupportedImports,
    stat: (which: number) => (kernel ? (kernel.kernel_direct_stat as (w: number) => number)(which) : 0),
    poisonIfHeld: () =>
      kernel !== null && (kernel.kernel_direct_poison_if_held as (booting: number) => number)(0) === 1,
  };
}

/** A kernel instance not yet bound to a process: see `prepareDirectKernel`. */
interface ThreadKernelInstance {
  kernelId: number;
  /** The kernel module instantiated on the shared kernel memory. */
  instance: WebAssembly.Instance;
  /** procslots.wat's table: filled with the process's bridge32 exports at attach. */
  slots: ProcSlots;
  /**
   * At attach: where this instance counts what it cannot serve, the
   * attachment's clock and host directories, and the process's mappings.
   */
  bind(
    unsupportedImports: Map<string, number>,
    attached: Pick<DirectKernelAttachment, "clock" | "hostRoots" | "hostFiles">,
    mappings: GuestMappings,
  ): void;
}

/** What this Worker's prepared instance was made from. */
let preparation: DirectKernelPreparation | null = null;
/** An instance prepared ahead of this realm's next attach. */
let prepared: ThreadKernelInstance | null = null;

/** The kernel memory this realm prepared an instance on, if any. */
export function preparedKernelMemory(): WebAssembly.Memory | undefined {
  return preparation?.memory;
}

/** The table through which the attached kernel instance calls its bridge. */
let attachedSlots: ProcSlots | null = null;

/**
 * [RUNTIME-WORKAROUND: JSC-SHARED-MEMORY-GROW-INSTANCE-TEARDOWN] Let go of
 * this Worker's in-thread kernel, so the Worker's drain can collect its
 * instances (program/wasm-instance-retention.ts): one prepared for an attach that
 * will not come, and the bridge of the one that attached. Call it only once
 * the Worker runs no more guest code.
 *
 * WHY the slots are emptied, although the table is garbage too: a spare makes
 * the table when it prepares, and the bridge only when it attaches. By then
 * JavaScriptCore's young collections treat the table as old. They keep it,
 * and with it the bridge, until a full collection. The drain forced about 100
 * collections, 0.4 to 0.6 s of work for each ended program, before one freed
 * the bridge. With the slots empty it takes two or three, about 3 ms.
 */
export function releaseDirectKernel(): void {
  prepared = null;
  if (attachedSlots !== null) {
    for (let slot = 0; slot < attachedSlots.length; slot++) attachedSlots.set(slot, null);
    attachedSlots = null;
  }
}

/**
 * Instantiate the kernel module now, so this Worker's next attach does not.
 * A spare Worker receives its preparation from the kernel Worker while it
 * waits for a process (see SpareWorkerPool).
 * Instantiation costs about 0.3 ms on Node, plus the garbage collection it
 * often triggers, and none of it then falls on a process's first syscall.
 * A failure leaves attach to instantiate, and report, as before.
 */
export function prepareDirectKernel(next: DirectKernelPreparation): void {
  preparation = next;
  if (prepared !== null) return;
  try {
    synchronizeReceivedKernelMemory(next.memory);
    prepared = instantiateKernel(preparation);
    // Without multi-memory there is nothing more to prepare.
    if (hasMultiMemory()) {
      bridge32();
      trampoline();
    }
  } catch {
    preparation = null;
  }
}

function instantiateKernel(source: DirectKernelPreparation): ThreadKernelInstance {
  const { kernelId, module, memory, imports, growGate } = source;
  const slotsExports = new WebAssembly.Instance(procSlots()).exports as Record<string, WebAssembly.ExportValue>;
  const script = hasMultiMemory() ? undefined : scriptProcSlots();
  let unsupportedImports = new Map<string, number>();
  let realtimeNs: (() => bigint) | null = null; // set when the kernel binds
  let timeOrigin = 0;
  let mappings: GuestMappings | null = null;
  let hostRoots: readonly HostMountRoot[] | undefined;
  let hostFiles: SharedArrayBuffer | undefined;
  let hostLookups: HostLookupImports | undefined;
  const readKernel = (pointer: number, length: number): Uint8Array | undefined => {
    const start = checkedKernelRange(memory, pointer, length);
    return start < 0 ? undefined : new Uint8Array(memory.buffer, start, length).slice();
  };
  const writeKernel = (pointer: number, bytes: Uint8Array): boolean => {
    const start = checkedKernelRange(memory, pointer, bytes.length);
    if (start >= 0) new Uint8Array(memory.buffer, start, bytes.length).set(bytes);
    return start >= 0;
  };
  /**
   * What a host directory import answers, or `ENOSYS` where this Worker serves
   * none: the kernel then leaves the call to the kernel Worker (`in_host_directory` in
   * crates/kernel/src/wasm_api.rs).
   */
  const lookUp = <T>(refused: T, run: (imports: HostLookupImports) => T): T => {
    if (hostRoots === undefined || hostLookupImports === null) return refused;
    return run(hostLookups ??= hostLookupImports({ read: readKernel, write: writeKernel }, hostRoots, hostFiles));
  };
  const unsupported = (name: string): void => {
    const count = (unsupportedImports.get(name) ?? 0) + 1;
    unsupportedImports.set(name, count);
    // Reaching one means the direct entry's eligibility let through a call
    // that needs the kernel Worker, and the program got ENOSYS for it. Say
    // so once per import, so the gap is visible instead of a silent failure.
    if (count === 1) {
      console.error(
        `[in-thread kernel] a direct syscall reached host import ${name}, which only the kernel Worker serves; `
        + "the call failed with ENOSYS. The direct entry's eligibility must send such calls to the kernel Worker.",
      );
    }
  };
  let testInstance: WebAssembly.Instance | null = null;
  const monotonicNs = isNode
    ? (): bigint => process.hrtime.bigint()
    : (): bigint => BigInt(Math.round((performance.timeOrigin + performance.now() - timeOrigin) * 1e6));
  const served: Record<string, WebAssembly.ExportValue | ((...args: never[]) => unknown)> = {
    host_proc_read_bytes: slotsExports.host_proc_read_bytes,
    host_proc_write_bytes: slotsExports.host_proc_write_bytes,
    host_proc_validate_range: slotsExports.host_proc_validate_range,
    ...script?.functions,
    // A process Worker is never provably quiescent while it runs syscalls
    // itself, so shared-mapping proofs fall back to the conservative path.
    host_proc_quiescent_epoch: () => -1n,
    host_clock_gettime: (clockId: number, secPtr: number, nsecPtr: number): number => {
      if (exitHoldingLock && testInstance !== null) {
        exitWhileHoldingLock(testInstance.exports as Record<string, unknown>, memory);
      }
      let ns: bigint;
      if (clockId === 1) ns = monotonicNs();
      else if (clockId === 0 && realtimeNs !== null) ns = realtimeNs();
      else return -ENOSYS; // The kernel asks for no other clock.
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
    host_monotonic_ns: (): number => Number(monotonicNs()),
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
    // WHY it never throws: that would unwind the kernel's frames and leave its
    // stack pointer where it was. An error without a number is that of a full
    // stack: there is no memory for this fork.
    host_proc_map: (bytes: bigint): bigint => {
      try {
        return BigInt(mappings === null ? -ENOSYS : mappings.map(Number(bytes)));
      } catch (error) {
        return BigInt(-((error as { errno?: number }).errno || ENOMEM));
      }
    },
    host_proc_unmap: (address: bigint, bytes: bigint): number => {
      toUnmap.push([Number(address), Number(bytes)]);
      return 0;
    },
    // It does not throw either.
    host_proc_make_private: (address: bigint, bytes: bigint): number => {
      try {
        if (mappings === null) return -ENOSYS;
        mappings.makePrivate(Number(address), Number(bytes));
        return 0;
      } catch (error) {
        return -((error as { errno?: number }).errno || ENOMEM);
      }
    },
    host_openat: (...call: Parameters<HostLookupImports["host_openat"]>) =>
      lookUp(BigInt(-ENOSYS), (host) => host.host_openat(...call)),
    host_close: (...call: Parameters<HostLookupImports["host_close"]>) =>
      lookUp(-ENOSYS, (host) => host.host_close(...call)),
    host_fstatat: (...call: Parameters<HostLookupImports["host_fstatat"]>) =>
      lookUp(-ENOSYS, (host) => host.host_fstatat(...call)),
    host_lstat_components: (...call: Parameters<HostLookupImports["host_lstat_components"]>) =>
      lookUp(-ENOSYS, (host) => host.host_lstat_components(...call)),
    host_readlinkat: (...call: Parameters<HostLookupImports["host_readlinkat"]>) =>
      lookUp(-ENOSYS, (host) => host.host_readlinkat(...call)),
    host_pread: (...call: Parameters<HostLookupImports["host_pread"]>) =>
      lookUp(-ENOSYS, (host) => host.host_pread(...call)),
    host_pwrite: (...call: Parameters<HostLookupImports["host_pwrite"]>) =>
      lookUp(-ENOSYS, (host) => host.host_pwrite(...call)),
    host_fstat: (...call: Parameters<HostLookupImports["host_fstat"]>) =>
      lookUp(-ENOSYS, (host) => host.host_fstat(...call)),
    host_mkdirat: (...call: Parameters<HostLookupImports["host_mkdirat"]>) =>
      lookUp(-ENOSYS, (host) => host.host_mkdirat(...call)),
    host_unlinkat: (...call: Parameters<HostLookupImports["host_unlinkat"]>) =>
      lookUp(-ENOSYS, (host) => host.host_unlinkat(...call)),
    host_renameat: (...call: Parameters<HostLookupImports["host_renameat"]>) =>
      lookUp(-ENOSYS, (host) => host.host_renameat(...call)),
    host_linkat: (...call: Parameters<HostLookupImports["host_linkat"]>) =>
      lookUp(-ENOSYS, (host) => host.host_linkat(...call)),
    host_symlinkat: (...call: Parameters<HostLookupImports["host_symlinkat"]>) =>
      lookUp(-ENOSYS, (host) => host.host_symlinkat(...call)),
    host_fchmodat: (...call: Parameters<HostLookupImports["host_fchmodat"]>) =>
      lookUp(-ENOSYS, (host) => host.host_fchmodat(...call)),
    host_fchmod: (...call: Parameters<HostLookupImports["host_fchmod"]>) =>
      lookUp(-ENOSYS, (host) => host.host_fchmod(...call)),
    host_utimensat: (...call: Parameters<HostLookupImports["host_utimensat"]>) =>
      lookUp(-ENOSYS, (host) => host.host_utimensat(...call)),
    host_ftruncate: (...call: Parameters<HostLookupImports["host_ftruncate"]>) =>
      lookUp(-ENOSYS, (host) => host.host_ftruncate(...call)),
    host_kernel_wake: () => unsupported("host_kernel_wake"),
    host_kernel_alarm: () => unsupported("host_kernel_alarm"),
    // [RUNTIME-WORKAROUND: JSC-BLOCKED-WAIT-GC-STARVATION] A thread asleep in
    // a direct syscall waits inside this instance; its bounded wait calls the
    // Worker's heap safepoint, as the submit module's channel wait does.
    host_heap_safepoint: createHeapSafepointImport(),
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
      unsupported(name);
      return imp.result === 0 ? undefined : i64 ? BigInt(-ENOSYS) : -ENOSYS;
    };
  }
  const instance = instantiateOnKernelMemory(memory, growGate,
    () => new WebAssembly.Instance(module, { env: envImports }));
  if (exitHoldingLock) testInstance = instance;
  // [RUNTIME-WORKAROUND: JSC-SHARED-MEMORY-GROW-INSTANCE-TEARDOWN]
  // It imports the kernel memory; on JavaScriptCore it lives until its Worker ends.
  noteKernelMemoryInstance(instance, memory);
  return {
    kernelId,
    instance,
    slots: script?.slots ?? slotsExports.table as WebAssembly.Table,
    bind(map, attached, guest) {
      unsupportedImports = map;
      ({ hostRoots, hostFiles } = attached);
      mappings = guest;
      const { clock } = attached;
      const { realtimeMinusMonotonicNs } = clock;
      realtimeNs = clock.realtime
        ? realtimeClockReader(clock.realtime)
        : () => monotonicNs() + realtimeMinusMonotonicNs;
      timeOrigin = clock.timeOrigin;
    },
  };
}

/** The prepared instance if it belongs to this attachment's kernel. */
function takePrepared(kernelId: number): ThreadKernelInstance | null {
  const instance = prepared;
  prepared = null;
  return instance !== null && instance.kernelId === kernelId ? instance : null;
}

/**
 * The kernel instance's host_proc_* functions for process `pid`: bridge32.wat
 * or bridge64.wat over its own Memory, or groupbridge32.wat over a group's
 * memory and this image's page table. An engine without multi-memory gets the
 * same in JavaScript. @internal Exported for tests.
 */
export function instantiateGuestBridge(
  memory: WebAssembly.Memory,
  growGate: number,
  pid: number,
  guest: DirectGuestMemory,
  ptrWidth: 4 | 8 = 4,
): ReturnType<typeof scriptGuestBridge> {
  if (!hasMultiMemory()) return scriptGuestBridge(memory, pid, guest);
  const immutable = (value: "i32" | "i64", initial: number | bigint): WebAssembly.Global =>
    new WebAssembly.Global({ value, mutable: false }, initial);
  const instance = instantiateOnKernelMemory(memory, growGate, () =>
    guest instanceof WebAssembly.Memory
      ? new WebAssembly.Instance(ptrWidth === 8 ? bridge64() : bridge32(), {
          k: { memory },
          p: { memory: guest },
          b: { pid: immutable("i32", pid) },
        })
      : new WebAssembly.Instance(groupBridge32(), {
          k: { memory },
          g: { memory: guest.memory },
          a: { live: guest.access.live, check: guest.access.check, span: guest.access.span },
          b: {
            pid: immutable("i32", pid),
            root: immutable("i32", guest.root),
            maximum: immutable("i32", guest.maximumPages),
            replica: immutable("i32", guest.replica),
            serial: immutable("i64", guest.serial),
            generation: immutable("i64", guest.generation),
          },
        }));
  // [RUNTIME-WORKAROUND: JSC-SHARED-MEMORY-GROW-INSTANCE-TEARDOWN]
  // It imports the kernel memory and the process's or its group's memory.
  noteKernelMemoryInstance(instance, memory);
  return instance.exports as ReturnType<typeof scriptGuestBridge>;
}

/** Let the kernel instance that `slots` belongs to reach process `pid`, until
 * `releaseDirectKernel`. @internal Exported for tests. */
export function bindGuestBridge(
  slots: ProcSlots,
  memory: WebAssembly.Memory,
  growGate: number,
  pid: number,
  guest: DirectGuestMemory,
  ptrWidth: 4 | 8 = 4,
): void {
  const bridge = instantiateGuestBridge(memory, growGate, pid, guest, ptrWidth);
  slots.set(0, bridge.host_proc_read_bytes);
  slots.set(1, bridge.host_proc_write_bytes);
  slots.set(2, bridge.host_proc_validate_range);
  attachedSlots = slots;
}

function instantiateAndAttach(
  attachment: DirectKernelAttachment,
  processMemory: DirectGuestMemory,
  ptrWidth: 4 | 8,
  mappings: GuestMappings,
  unsupportedImports: Map<string, number>,
): Record<string, unknown> {
  const { kernelId, module, memory, imports, growGate, pid, tid, owner } = attachment;
  synchronizeReceivedKernelMemory(memory);
  // `module` is the kernel Worker's compiled module, so engines share its
  // code: each function is compiled on its first call, mostly once per host
  // process or page rather than per Worker. docs/in-thread-kernel.md, "First
  // use", has the cost and why nothing compiles the path ahead of time.
  const bound = takePrepared(kernelId)
    ?? instantiateKernel({ kernelId, module, memory, imports, growGate });
  // The program may have left little of the engine's stack. If it is too little
  // for the kernel this traps, before any lock is taken.
  (bound.instance.exports.kernel_direct_reserve_stack as (small: number) => void)(SMALL_STACK);
  bindGuestBridge(bound.slots, memory, growGate, pid, processMemory, ptrWidth);
  const { clock, hostRoots, hostFiles } = attachment;
  bound.bind(unsupportedImports, { clock, hostRoots, hostFiles }, mappings);
  const kernel = bound.instance.exports as Record<string, unknown>;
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
  // the boot area, which only one booting instance uses at a time. Its word
  // names this Worker: the supervisor ends it only once it has given the area
  // back, and gives it back for a Worker that is gone.
  for (let holder; (holder = Atomics.compareExchange(words, lock, 0, owner)) !== 0;) Atomics.wait(words, lock, holder, 1);
  let desc = 0;
  let attached = false;
  if (holdBootArea !== undefined) keepBootArea(words, lock);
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
    // Not only the next Worker can wait here, but the supervisor as well.
    Atomics.notify(words, lock);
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
