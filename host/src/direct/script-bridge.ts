/**
 * What bridge32.wat, bridge64.wat and groupbridge32.wat do, for an engine that
 * cannot run them: they import two memories, which Safari can since 27.3.
 *
 * Fork and the loader need the bridge, because their state is in the kernel's
 * memory. System calls do not: without multi-memory a process sends all of
 * them to the kernel Worker, so few bytes pass through here.
 *
 * WHY JavaScript: only it reaches two memories in such an engine
 * (Implementation Language Contract). Remove this file once no supported
 * browser lacks multi-memory (docs/browser-support.md).
 */
import { PROCESS_PAGE_SHARED } from "../generated/abi";
import { MEMORY_GROUP_HOST_ACCESS_SHARED } from "../generated/program-extensions";
import type { DirectGroupMemory } from "./direct-kernel-instance";

/** (pid, guest address, kernel address or length, length or access) -> 0 or a negated errno. */
type Proc = (pid: number, address: bigint, a: number, b: number) => number;

/** Where the kernel instance finds its bridge, as in procslots.wat's table. */
export interface ProcSlots {
  readonly length: number;
  set(slot: number, value: WebAssembly.ExportValue | Proc | null): void;
}

const EFAULT = 14;
const EINVAL = 22;
/** Page rights and values of `access`, as in groupbridge32.wat. */
const READ = 1;
const WRITE = 2;

/** Two memories of no pages. */
const TWO_MEMORIES = new Uint8Array([0, 97, 115, 109, 1, 0, 0, 0, 5, 5, 2, 0, 0, 0, 0]);
let supported: boolean | undefined;

/** Whether this engine runs the Wasm bridges. A test on Node can say no. */
export function hasMultiMemory(): boolean {
  if (typeof process !== "undefined" && process.env?.KANDELO_TEST_NO_MULTI_MEMORY === "1") return false;
  return supported ??= WebAssembly.validate(TWO_MEMORIES);
}

/** procslots.wat's table and functions. The kernel imports the functions
 * directly, because a Wasm table cannot hold a JavaScript function. */
export function scriptProcSlots(): { slots: ProcSlots; functions: Record<string, Proc> } {
  const held: (Proc | null)[] = [null, null, null];
  const through = (slot: number): Proc => (pid, address, a, b) => held[slot]!(pid, address, a, b);
  return {
    slots: { length: held.length, set: (slot, value) => { held[slot] = value as Proc | null; } },
    functions: {
      host_proc_read_bytes: through(0),
      host_proc_write_bytes: through(1),
      host_proc_validate_range: through(2),
    },
  };
}

const inside = (memory: WebAssembly.Memory, at: number, length: number): boolean =>
  at + length <= memory.buffer.byteLength;

/**
 * The kernel's host_proc_* functions for process `pid`. None of them throws:
 * that would unwind the kernel's frames while it may hold its lock.
 */
export function scriptGuestBridge(
  kernel: WebAssembly.Memory, pid: number, guest: WebAssembly.Memory | DirectGroupMemory,
): Record<"host_proc_read_bytes" | "host_proc_write_bytes" | "host_proc_validate_range", Proc> {
  const flat = guest instanceof WebAssembly.Memory;
  const memory = flat ? guest : guest.memory;
  /** 0 if this process, still running this image, may use all of a range, or
   * what the kernel hears instead. */
  const refusal = (asked: number, address: bigint, length: number, access: number): number => {
    if (asked !== pid) return -EFAULT;
    if (flat) {
      return address <= BigInt(memory.buffer.byteLength) && inside(memory, Number(address), length) ? 0 : -EFAULT;
    }
    if (address > 0xffff_ffffn
        || guest.access.live(guest.root, guest.replica, guest.serial, guest.generation) !== 0) return -EFAULT;
    const fault = guest.access.check(guest.root, guest.maximumPages, address, BigInt(length), access);
    // Only the kernel Worker can give the process a page of its own there.
    return fault === MEMORY_GROUP_HOST_ACCESS_SHARED ? PROCESS_PAGE_SHARED : fault === 0 ? 0 : -EFAULT;
  };
  /** Where a range starts in `memory`, and how much of it lies there in one piece. */
  const find = (address: bigint, length: number, access: number): { at: number; count: number } => {
    if (flat) return { at: Number(address), count: length };
    const found = BigInt.asUintN(64, guest.access.span(
      guest.root, guest.maximumPages, address, BigInt(length), access) as bigint);
    return { at: Number(found & 0xffff_ffffn), count: Number(found >> 32n) };
  };
  const copy = (access: number): Proc => (asked, signed, a, b) => {
    let address = BigInt.asUintN(64, signed), at = a >>> 0, length = b >>> 0;
    if (!inside(kernel, at, length)) return -EFAULT;
    const refused = refusal(asked, address, length, access);
    if (refused !== 0) return refused;
    while (length > 0) {
      const run = find(address, length, access);
      if (run.count === 0 || !inside(memory, run.at, run.count)) return -EFAULT;
      const ours = new Uint8Array(kernel.buffer, at, run.count);
      const theirs = new Uint8Array(memory.buffer, run.at, run.count);
      if (access === READ) ours.set(theirs);
      else theirs.set(ours);
      address += BigInt(run.count);
      at += run.count;
      length -= run.count;
    }
    return 0;
  };
  return {
    host_proc_read_bytes: copy(READ),
    host_proc_write_bytes: copy(WRITE),
    host_proc_validate_range: (asked, address, length, access) => {
      if (!flat && access !== READ && access !== WRITE) return -EINVAL;
      return refusal(asked, BigInt.asUintN(64, address), length >>> 0, access);
    },
  };
}
