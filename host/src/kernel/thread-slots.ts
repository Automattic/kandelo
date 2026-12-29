/**
 * A thread's own memory, as the kernel hands it out
 * (`runtime_core::thread_slots`): where it is, and when it may be used again.
 * The host only finds its parts.
 */
import { WASM_PAGE_SIZE } from "../shared/constants";
import {
  PROCESS_MEMORY_THREAD_SLOT_CHANNEL_PRIMARY_PAGE,
  PROCESS_MEMORY_THREAD_SLOT_FORK_SAVE_PAGE,
  THREAD_SLOT_LAUNCH_RECORD_BYTES,
  THREAD_SLOT_RECORD_BYTES,
} from "../generated/abi";
import { readRecordFields } from "./record";

export interface ThreadTlsAllocation {
  readonly offset: number;
  readonly byteLength: number;
}

/** One slot, as byte offsets in the process memory. The kernel takes it back by
 * `id`. */
export interface ThreadSlot {
  readonly id: number;
  readonly address: number;
  readonly forkSaveOffset: number;
  readonly channelOffset: number;
  /** The thread's variables, which are not in the slot. */
  readonly tls: ThreadTlsAllocation;
}

/** The parts of the slot at `address`. */
export function threadSlotAt(id: number, address: number, tls: ThreadTlsAllocation): ThreadSlot {
  return {
    id,
    address,
    forkSaveOffset: address + PROCESS_MEMORY_THREAD_SLOT_FORK_SAVE_PAGE * WASM_PAGE_SIZE,
    channelOffset: address + PROCESS_MEMORY_THREAD_SLOT_CHANNEL_PRIMARY_PAGE * WASM_PAGE_SIZE,
    tls,
  };
}

/** What the kernel says about a thread that `clone` just made. */
export interface KernelThreadLaunch {
  readonly slot: ThreadSlot;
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
export function decodeThreadSlot(record: Uint8Array): ThreadSlot {
  const [id, address, offset, byteLength] = readRecordFields(record, THREAD_SLOT_RECORD_BYTES / 8);
  return threadSlotAt(id, address, { offset, byteLength });
}

/** Decode what the kernel wrote about the thread of a `clone`. */
export function decodeThreadLaunch(record: Uint8Array): KernelThreadLaunch {
  const [tid, fnPtr, argPtr, stackPtr, tlsPtr, ctidPtr, parentTidPtr] =
    readRecordFields(record, THREAD_SLOT_LAUNCH_RECORD_BYTES / 8).slice(THREAD_SLOT_RECORD_BYTES / 8);
  return { slot: decodeThreadSlot(record), tid, fnPtr, argPtr, stackPtr, tlsPtr, ctidPtr, parentTidPtr };
}
