/**
 * The host's part in a thread's own memory (`runtime_core::thread_slots`).
 *
 * The kernel decides how large a thread's slot is, where, and when it may be
 * used again. The host makes the memory there ready, because only the engine
 * can grow it.
 */
import { PAGES_PER_THREAD, WASM_PAGE_SIZE } from "./constants";
import {
  PROCESS_MEMORY_THREAD_SLOT_CHANNEL_PRIMARY_PAGE,
  PROCESS_MEMORY_THREAD_SLOT_FORK_SAVE_PAGE,
  PROCESS_MEMORY_THREAD_SLOT_TLS_PAGE,
  THREAD_SLOT_LAUNCH_RECORD_BYTES,
  THREAD_SLOT_RECORD_BYTES,
} from "./generated/abi";
import { readRecordFields } from "./kernel-record";
import { growMemoryToCover } from "./process-memory";
import { fillProcessBytes, prepareChannel } from "./process-memory-views";

export interface ThreadTlsAllocation {
  readonly offset: number;
  readonly byteLength: number;
}

/** One slot, as byte offsets in the process memory. */
export interface ThreadSlot {
  readonly address: number;
  readonly byteLength: number;
  /** A page the slot's owner has for itself: a thread's TLS block when it
   * fits, or a `vfork` child's scratch space. */
  readonly controlOffset: number;
  readonly forkSaveOffset: number;
  readonly channelOffset: number;
  readonly tls: ThreadTlsAllocation;
}

/** A slot the kernel handed out. It takes it back by `id`. */
export interface KernelThreadSlot extends ThreadSlot {
  readonly id: number;
}

/** The parts of the slot at `address`, which every slot has. */
export function threadSlotAt(address: number, byteLength: number, tls: ThreadTlsAllocation): ThreadSlot {
  return {
    address,
    byteLength,
    controlOffset: address + PROCESS_MEMORY_THREAD_SLOT_TLS_PAGE * WASM_PAGE_SIZE,
    forkSaveOffset: address + PROCESS_MEMORY_THREAD_SLOT_FORK_SAVE_PAGE * WASM_PAGE_SIZE,
    channelOffset: address + PROCESS_MEMORY_THREAD_SLOT_CHANNEL_PRIMARY_PAGE * WASM_PAGE_SIZE,
    tls,
  };
}

/** What the kernel says about a thread that `clone` just made. */
export interface KernelThreadLaunch {
  readonly slot: KernelThreadSlot;
  readonly tid: number;
  readonly fnPtr: number;
  readonly argPtr: number;
  readonly stackPtr: number;
  readonly tlsPtr: number;
  /** The word the kernel clears when the thread ends, or 0. */
  readonly ctidPtr: number;
  /** The caller's word that has the thread's id, or 0. */
  readonly parentTidPtr: number;
}

/** Decode a slot as `thread_slot_contract` in crates/shared lays it out. */
export function decodeThreadSlot(record: Uint8Array): KernelThreadSlot {
  const [id, address, byteLength, tlsOffset, tlsLength] = readRecordFields(record, THREAD_SLOT_RECORD_BYTES / 8);
  return { id, ...threadSlotAt(address, byteLength, { offset: tlsOffset, byteLength: tlsLength }) };
}

/** Decode what `kernel_thread_create` wrote. */
export function decodeThreadLaunch(record: Uint8Array): KernelThreadLaunch {
  const [tid, fnPtr, argPtr, stackPtr, tlsPtr, ctidPtr, parentTidPtr] =
    readRecordFields(record, THREAD_SLOT_LAUNCH_RECORD_BYTES / 8).slice(THREAD_SLOT_RECORD_BYTES / 8);
  return { slot: decodeThreadSlot(record), tid, fnPtr, argPtr, stackPtr, tlsPtr, ctidPtr, parentTidPtr };
}

/** Grow the memory over a new slot and clear what its last owner left. */
export function prepareThreadSlot(memory: WebAssembly.Memory, slot: ThreadSlot, ptrWidth: 4 | 8): void {
  growMemoryToCover(memory, slot.address + slot.byteLength, ptrWidth);
  prepareChannel(memory, slot.channelOffset);
  fillProcessBytes(memory, slot.controlOffset, WASM_PAGE_SIZE, 0);
  fillProcessBytes(memory, slot.forkSaveOffset, WASM_PAGE_SIZE, 0);
  if (slot.byteLength > PAGES_PER_THREAD * WASM_PAGE_SIZE) {
    fillProcessBytes(memory, slot.tls.offset, slot.tls.byteLength, 0);
  }
}
